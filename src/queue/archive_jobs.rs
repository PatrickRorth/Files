//! Queue jobs for archives: extracting (from a ZIP by Files itself, other types through 7-Zip or tar) and
//! compressing to a ZIP. They share the copy queue's progress, pause, stop and name-conflict questions.

use super::{Choice, Queue};
use crate::archive;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::time::{Duration, UNIX_EPOCH};

const CHUNK: usize = 1 << 20;

/// Files and bytes a job will handle. Paths inside a ZIP count their entries; when extracting, a ZIP counts
/// what is inside it (other archive types can't be counted, so their progress is shown without a total).
pub(super) fn count(paths: &[String], extract: bool) -> (u64, u64) {
    let (mut files, mut bytes) = (0u64, 0u64);
    for p in paths {
        let path = Path::new(p);
        let zip_inner = if extract && path.is_file() && archive::is_archive(path) {
            if !archive::is_zip(path) {
                continue;
            }
            Some((path.to_path_buf(), String::new()))
        } else if !path.exists() {
            archive::split(p)
        } else {
            None
        };
        match zip_inner {
            Some((zip, inner)) => {
                let Ok(all) = archive::all_items(&zip) else { continue };
                let pre = format!("{}/", inner.to_lowercase());
                for it in all.iter() {
                    let l = it.name.to_lowercase();
                    if !it.dir && (inner.is_empty() || l == inner.to_lowercase() || l.starts_with(&pre)) {
                        files += 1;
                        bytes += it.size;
                    }
                }
            }
            None => {
                let (f, b) = super::count(std::slice::from_ref(p));
                files += f;
                bytes += b;
            }
        }
    }
    (files, bytes)
}

fn os_path(rel: &str) -> String {
    rel.replace('/', &MAIN_SEPARATOR.to_string())
}

fn set_mtime(p: &Path, ms: f64) {
    if ms > 0.0 {
        if let Ok(f) = std::fs::File::options().write(true).open(p) {
            let _ = f.set_modified(UNIX_EPOCH + Duration::from_millis(ms as u64));
        }
    }
}

impl Queue {
    fn add_result(&self, id: u64, p: &Path, merged: bool) {
        let s = p.to_string_lossy().into_owned();
        self.with(id, |j| {
            if !j.results.iter().any(|r| r.eq_ignore_ascii_case(&s)) {
                j.results.push(s);
                j.merged.push(merged);
            }
        });
    }

    /// Extracts `inner` ("" = everything) from an archive Files can open (ZIP, 7z, tar) into `d`. A folder or file
    /// inside it lands in `d` under its own name; everything lands directly in `d`.
    pub(super) fn extract_zip(&self, id: u64, zip: &Path, inner: &str, d: &Path) {
        let all = match archive::all_items(zip) {
            Ok(a) => a,
            Err(e) => return self.error(id, e),
        };
        let lower = inner.to_lowercase();
        let pre = format!("{lower}/");
        let picks = |name: &str| {
            let l = name.to_lowercase();
            inner.is_empty() || l == lower || l.starts_with(&pre)
        };
        let picked: Vec<&archive::Item> = all.iter().filter(|it| picks(&it.name)).collect();
        if picked.is_empty() {
            return self.error(id, format!("“{inner}” isn't in {}.", zip.display()));
        }
        // Where an entry goes: relative to the picked folder's parent, so the folder itself is recreated.
        let cut = inner.rfind('/').map_or(0, |i| i + 1);
        let rel_of = |name: &str| if inner.is_empty() { name.to_string() } else { name[cut..].to_string() };
        // Top-level items that existed before (folders get merged, which undo leaves alone).
        let mut existed: HashMap<String, bool> = HashMap::new();
        for it in &picked {
            let rel = rel_of(&it.name);
            let top_name = rel.split('/').next().unwrap_or(&rel).to_string();
            existed.entry(top_name.to_lowercase()).or_insert_with(|| d.join(&top_name).exists());
        }
        // Folders first (also empty ones), then the files in the archive's own order.
        for it in picked.iter().filter(|it| it.dir) {
            let rel = rel_of(&it.name);
            let target = d.join(os_path(&rel));
            if let Err(e) = std::fs::create_dir_all(&target) {
                self.error(id, format!("{}: {}", target.display(), crate::friendly(e)));
            } else if !rel.contains('/') {
                self.add_result(id, &target, existed.get(&rel.to_lowercase()).copied().unwrap_or(false));
            }
        }
        let mut stopped = false;
        let r = archive::for_each_file(zip, &|n| picks(n), &mut |it, reader| {
            if !self.wait_if_paused(id) {
                stopped = true;
                return Ok(false);
            }
            let rel = rel_of(&it.name);
            let top_name = rel.split('/').next().unwrap_or(&rel).to_string();
            let top = d.join(&top_name);
            let was = existed.get(&top_name.to_lowercase()).copied().unwrap_or(false);
            let mut target = d.join(os_path(&rel));
            let parent = target.parent().unwrap_or(d).to_path_buf();
            if let Err(e) = std::fs::create_dir_all(&parent) {
                self.error(id, format!("{}: {}", parent.display(), crate::friendly(e)));
                return Ok(true);
            }
            if let Ok(tm) = std::fs::symlink_metadata(&target) {
                if tm.is_dir() {
                    self.error(id, format!("{}: there is a folder with that name.", target.display()));
                    return Ok(true);
                }
                match self.decide_info(id, (it.size, it.modified as u64, false), &target) {
                    None => {
                        stopped = true;
                        return Ok(false);
                    }
                    Some(Choice::Skip) => {
                        self.with(id, |j| {
                            j.skipped += 1;
                            j.done_files += 1;
                        });
                        self.progress(id, it.size, None);
                        return Ok(true);
                    }
                    Some(Choice::Keep) => {
                        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        target = crate::unique_path(&parent, &name, false, false);
                    }
                    Some(Choice::Replace) => {
                        if let Err(e) = crate::discard_replaced(&target) {
                            self.error(id, format!("{}: couldn't replace it ({e}).", target.display()));
                            return Ok(true);
                        }
                        self.with(id, |j| j.replaced.push(target.to_string_lossy().into_owned()));
                    }
                }
            }
            let label = it.name.rsplit('/').next().unwrap_or(&it.name).to_string();
            self.progress(id, 0, Some(&label));
            match self.write_entry(id, reader, &target) {
                Ok(true) => {
                    set_mtime(&target, it.modified);
                    self.with(id, |j| j.done_files += 1);
                    // A file at the top keeps its final name (it may have become "name (2)").
                    self.add_result(id, if rel.contains('/') { &top } else { &target }, was && rel.contains('/'));
                    Ok(true)
                }
                Ok(false) => {
                    let _ = std::fs::remove_file(&target);
                    stopped = true;
                    Ok(false)
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&target);
                    self.error(id, format!("{}: {e}", it.name));
                    Ok(true)
                }
            }
        });
        if let Err(e) = r {
            if !stopped {
                self.error(id, e);
            }
        }
    }

    /// Streams one entry to `target` with progress. Ok(false) = the job was stopped.
    fn write_entry(&self, id: u64, f: &mut dyn Read, target: &Path) -> Result<bool, String> {
        let mut out = std::fs::File::options().write(true).create_new(true).open(target).map_err(crate::friendly)?;
        let mut buf = vec![0u8; CHUNK];
        loop {
            if !self.wait_if_paused(id) {
                return Ok(false);
            }
            let n = f.read(&mut buf).map_err(|e| format!("couldn't read it from the archive ({e})"))?;
            if n == 0 {
                return Ok(true);
            }
            out.write_all(&buf[..n]).map_err(crate::friendly)?;
            self.progress(id, n as u64, None);
        }
    }

    /// 7z, rar, tar and the rest: 7-Zip if it is installed, otherwise Windows' own tar. Existing names are kept
    /// (7-Zip renames the new file, tar skips it), so nothing is overwritten.
    pub(super) fn extract_external(&self, id: u64, file: &Path, d: &Path) {
        let names = |d: &Path| -> Vec<String> { std::fs::read_dir(d).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default() };
        if let Err(e) = std::fs::create_dir_all(d) {
            return self.error(id, format!("{}: {}", d.display(), crate::friendly(e)));
        }
        let before = names(d);
        let seven = archive::seven_zip();
        let label = format!("Extracting {} with {}…", file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), if seven.is_some() { "7-Zip" } else { "tar" });
        self.progress(id, 0, Some(&label));
        let mut cmd = match &seven {
            Some(sz) => {
                let mut c = std::process::Command::new(sz);
                c.arg("x").arg("-y").arg("-aou").arg("-bso0").arg("-bsp0").arg(format!("-o{}", d.display())).arg(file);
                c
            }
            None => {
                let mut c = std::process::Command::new("tar.exe");
                c.arg("-xkf").arg(file).arg("-C").arg(d);
                c
            }
        };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // no console window
        }
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return self.error(id, format!("Couldn't start {}: {e}", if seven.is_some() { "7-Zip" } else { "tar" })),
        };
        let status = loop {
            if self.cancelled(id) {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                Err(e) => return self.error(id, e.to_string()),
            }
        };
        if !status.success() {
            let mut msg = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut msg);
            }
            let msg = msg.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("").to_string();
            let hint = if seven.is_none() { " Installing 7-Zip (7-zip.org) lets Files extract more archive types." } else { "" };
            self.error(id, format!("{} couldn't be extracted{}.{hint}", file.display(), if msg.is_empty() { String::new() } else { format!(": {msg}") }));
        }
        let after = names(d);
        for n in after.iter().filter(|n| !before.iter().any(|b| b.eq_ignore_ascii_case(n))) {
            self.add_result(id, &d.join(n), false);
        }
        self.with(id, |j| j.done_files += 1);
    }

    /// Puts `sources` into a new ZIP at `dest` ("name (2).zip" if that exists). Already-compressed files (photos,
    /// videos, archives) are stored as they are, which is much faster and hardly bigger.
    pub(super) fn compress(&self, id: u64, sources: &[String], dest: &str) {
        let (files, bytes) = super::count(sources);
        self.with(id, |j| {
            j.total_files = files;
            j.total_bytes = bytes;
            j.status = "running".into();
        });
        self.emit(true);
        let want = PathBuf::from(dest);
        let dir = want.parent().unwrap_or(Path::new("")).to_path_buf();
        let name = want.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Archive.zip".into());
        let target = crate::unique_path(&dir, &name, false, false);
        let file = match std::fs::File::options().write(true).create_new(true).open(&target) {
            Ok(f) => f,
            Err(e) => return self.error(id, format!("{}: {}", target.display(), crate::friendly(e))),
        };
        let mut zw = zip::ZipWriter::new(std::io::BufWriter::new(file));
        let ok = self.compress_into(id, &mut zw, sources, &target);
        let finished = zw.finish().map_err(|e| e.to_string());
        if !ok || finished.is_err() {
            let _ = std::fs::remove_file(&target);
            if let Err(e) = finished {
                self.error(id, format!("Couldn't finish the ZIP: {e}"));
            }
            return;
        }
        self.add_result(id, &target, false);
    }

    fn compress_into(&self, id: u64, zw: &mut zip::ZipWriter<std::io::BufWriter<std::fs::File>>, sources: &[String], target: &Path) -> bool {
        use zip::write::SimpleFileOptions;
        const STORED: [&str; 22] = ["jpg", "jpeg", "png", "gif", "webp", "heic", "avif", "mp4", "mkv", "mov", "avi", "webm", "mp3", "m4a", "aac", "flac", "ogg", "zip", "7z", "rar", "gz", "xz"];
        let mut buf = vec![0u8; CHUNK];
        for src in sources {
            let s = PathBuf::from(src);
            let base = s.parent().unwrap_or(Path::new("")).to_path_buf();
            let mut stack = vec![s.clone()];
            while let Some(p) = stack.pop() {
                if !self.wait_if_paused(id) {
                    return false;
                }
                if crate::same_path(&p, target) {
                    continue;
                }
                let rel = p.strip_prefix(&base).unwrap_or(&p).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
                let Ok(m) = std::fs::metadata(&p) else {
                    self.error(id, format!("{}: it no longer exists.", p.display()));
                    continue;
                };
                let when = archive::to_zip_time(m.modified().unwrap_or(UNIX_EPOCH));
                if m.is_dir() {
                    if let Err(e) = zw.add_directory(format!("{rel}/"), SimpleFileOptions::default().last_modified_time(when)) {
                        self.error(id, format!("{}: {e}", p.display()));
                        continue;
                    }
                    match std::fs::read_dir(&p) {
                        Ok(rd) => {
                            let mut kids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                            kids.sort();
                            stack.extend(kids.into_iter().rev());
                        }
                        Err(e) => self.error(id, format!("{}: {}", p.display(), crate::friendly(e))),
                    }
                    continue;
                }
                let mut f = match std::fs::File::open(&p) {
                    Ok(f) => f,
                    Err(e) => {
                        self.error(id, format!("{}: {}", p.display(), crate::friendly(e)));
                        continue;
                    }
                };
                let x = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                let method = if STORED.contains(&x.as_str()) { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
                let opts = SimpleFileOptions::default().compression_method(method).last_modified_time(when).large_file(m.len() >= 0xFFFF_FFFF);
                if let Err(e) = zw.start_file(rel.as_str(), opts) {
                    self.error(id, format!("{}: {e}", p.display()));
                    continue;
                }
                let label = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.progress(id, 0, Some(&label));
                loop {
                    if !self.wait_if_paused(id) {
                        return false;
                    }
                    let n = match f.read(&mut buf) {
                        Ok(n) => n,
                        Err(e) => {
                            self.error(id, format!("{}: {}", p.display(), crate::friendly(e)));
                            break;
                        }
                    };
                    if n == 0 {
                        break;
                    }
                    if let Err(e) = zw.write_all(&buf[..n]) {
                        self.error(id, format!("Couldn't write the ZIP: {}", crate::friendly(e)));
                        return false;
                    }
                    self.progress(id, n as u64, None);
                }
                self.with(id, |j| j.done_files += 1);
            }
        }
        true
    }
}
