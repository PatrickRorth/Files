//! Archives as folders: paths like `C:\x\photos.zip\2024\a.jpg` are listed, read and extracted straight from the
//! archive. ZIP, 7z, tar and tar.gz open like folders; other types (rar, xz…) are only extracted, with 7-Zip if
//! it is installed or Windows' tar. Whole 7z and tar archives are also extracted that way.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

pub type Zip = zip::ZipArchive<BufReader<File>>;

/// One entry inside a ZIP. `name` is the full path inside it, with `/` and no trailing slash.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified: f64,
    pub index: Option<usize>,
}

pub fn is_zip(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Zip,
    SevenZ,
    Tar,
    TarGz,
}

/// Archive types that open like folders.
pub fn kind(p: &Path) -> Option<Kind> {
    let n = p.file_name()?.to_string_lossy().to_lowercase();
    if n.ends_with(".zip") {
        Some(Kind::Zip)
    } else if n.ends_with(".7z") {
        Some(Kind::SevenZ)
    } else if n.ends_with(".tar") {
        Some(Kind::Tar)
    } else if n.ends_with(".tar.gz") || n.ends_with(".tgz") {
        Some(Kind::TarGz)
    } else {
        None
    }
}

pub fn is_browsable(p: &Path) -> bool {
    kind(p).is_some()
}

/// Archive types Files can extract (ZIP itself, the rest through 7-Zip or tar).
pub fn is_archive(p: &Path) -> bool {
    let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    [".zip", ".7z", ".rar", ".tar", ".gz", ".tgz", ".bz2", ".tbz2", ".xz", ".txz", ".cab", ".iso", ".zst"].iter().any(|x| n.ends_with(x))
}

/// For a path inside a ZIP (or the ZIP file itself): the ZIP file and the path inside it (`a/b`, or "" for the top).
/// Real folders and files win: this only applies when the path isn't an ordinary folder.
pub fn split(p: &str) -> Option<(PathBuf, String)> {
    let path = Path::new(p);
    if let Ok(m) = std::fs::metadata(path) {
        return (m.is_file() && is_browsable(path)).then(|| (path.to_path_buf(), String::new()));
    }
    let mut inner: Vec<String> = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        inner.push(cur.file_name()?.to_string_lossy().into_owned());
        if let Ok(m) = std::fs::metadata(parent) {
            if m.is_file() && is_browsable(parent) {
                inner.reverse();
                return Some((parent.to_path_buf(), inner.join("/")));
            }
            return None;
        }
        cur = parent;
    }
    None
}

pub fn open(zip: &Path) -> Result<Zip, String> {
    let f = File::open(zip).map_err(|e| format!("Couldn't open {}: {e}", zip.display()))?;
    zip::ZipArchive::new(BufReader::new(f)).map_err(|e| format!("{} isn't a ZIP file Files can read ({e}).", zip.display()))
}

/// ZIP names are UTF-8 when the ZIP says so; older Windows ZIPs use the console code page (CP850 in Denmark).
pub fn decode_name(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
        unsafe {
            let n = MultiByteToWideChar(CP_OEMCP, 0, raw.as_ptr(), raw.len() as i32, std::ptr::null_mut(), 0);
            if n > 0 {
                let mut w = vec![0u16; n as usize];
                MultiByteToWideChar(CP_OEMCP, 0, raw.as_ptr(), raw.len() as i32, w.as_mut_ptr(), n);
                return String::from_utf16_lossy(&w);
            }
        }
    }
    String::from_utf8_lossy(raw).into_owned()
}

/// A ZIP name made safe: `/` separators, no leading slash, and never `..` (so nothing lands outside the target).
pub fn clean(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split(['/', '\\']).filter(|s| !s.is_empty() && *s != ".").collect();
    if parts.is_empty() || parts.iter().any(|s| *s == ".." || s.contains(':')) {
        return None;
    }
    Some(parts.join("/"))
}

/// Every entry, with the folders that only exist as part of a path added.
pub fn items(z: &mut Zip) -> Vec<Item> {
    let mut b = Builder::default();
    for i in 0..z.len() {
        let Ok(f) = z.by_index_raw(i) else { continue };
        let Some(name) = clean(&decode_name(f.name_raw())) else { continue };
        let dir = f.is_dir();
        let modified = f.last_modified().map(zip_time_ms).unwrap_or(0.0);
        let size = f.size();
        drop(f);
        b.push(name, dir, size, modified, i);
    }
    b.out
}

#[derive(Default)]
struct Builder {
    out: Vec<Item>,
    seen: std::collections::HashSet<String>,
}

impl Builder {
    fn push(&mut self, name: String, dir: bool, size: u64, modified: f64, i: usize) {
        let (out, seen) = (&mut self.out, &mut self.seen);
        // Parent folders that have no entry of their own.
        let mut acc = String::new();
        let comps: Vec<&str> = name.split('/').collect();
        for c in &comps[..comps.len() - 1] {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(c);
            if seen.insert(acc.to_lowercase()) {
                out.push(Item { name: acc.clone(), dir: true, size: 0, modified, index: None });
            }
        }
        if seen.insert(name.to_lowercase()) {
            out.push(Item { name, dir, size: if dir { 0 } else { size }, modified, index: Some(i) });
        } else if let Some(it) = out.iter_mut().find(|it| it.name.eq_ignore_ascii_case(&name)) {
            // A folder entry that came after its files: keep its date.
            it.index = Some(i);
            it.modified = modified;
        }
    }
}

type Index = (u64, std::time::SystemTime, std::sync::Arc<Vec<Item>>);
static INDEX: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, Index>>> = std::sync::Mutex::new(None);

/// Every entry of any archive that opens like a folder. 7z and tar listings are remembered until the file
/// changes (a tar.gz has to be read to the end to list it).
pub fn all_items(path: &Path) -> Result<std::sync::Arc<Vec<Item>>, String> {
    let k = kind(path).ok_or_else(|| format!("{} isn't an archive Files can open.", path.display()))?;
    if k == Kind::Zip {
        return Ok(std::sync::Arc::new(items(&mut open(path)?)));
    }
    let m = std::fs::metadata(path).map_err(|e| format!("Couldn't open {}: {e}", path.display()))?;
    let stamp = (m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH));
    if let Some((l, t, v)) = INDEX.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|h| h.get(path)) {
        if (*l, *t) == stamp {
            return Ok(v.clone());
        }
    }
    let mut b = Builder::default();
    match k {
        Kind::SevenZ => {
            let a = sevenz_rust2::Archive::open(path).map_err(|e| format!("{} isn't a 7z file Files can read ({e}).", path.display()))?;
            for (i, f) in a.files.iter().enumerate() {
                if f.is_anti_item {
                    continue;
                }
                let Some(name) = clean(&f.name) else { continue };
                let modified = if f.has_last_modified_date { nt_ms(f.last_modified_date.into()) } else { 0.0 };
                b.push(name, f.is_directory, f.size, modified, i);
            }
        }
        _ => {
            let mut t = tar_open(path, k)?;
            for (i, e) in t.entries().map_err(|e| tar_err(path, e))?.enumerate() {
                let e = e.map_err(|e| tar_err(path, e))?;
                let Some(name) = tar_name(&e) else { continue };
                let h = e.header();
                let dir = h.entry_type().is_dir();
                if !(dir || h.entry_type().is_file()) {
                    continue; // links and special entries
                }
                b.push(name, dir, h.size().unwrap_or(0), h.mtime().map(|t| t as f64 * 1000.0).unwrap_or(0.0), i);
            }
        }
    }
    let v = std::sync::Arc::new(b.out);
    let mut g = INDEX.lock().unwrap_or_else(|e| e.into_inner());
    let h = g.get_or_insert_with(Default::default);
    if h.len() > 20 {
        h.clear();
    }
    h.insert(path.to_path_buf(), (stamp.0, stamp.1, v.clone()));
    Ok(v)
}

/// NT time (100 ns since 1601) to Unix milliseconds.
fn nt_ms(t: u64) -> f64 {
    (t as f64 / 10_000.0) - 11_644_473_600_000.0
}

fn tar_err(path: &Path, e: std::io::Error) -> String {
    format!("{} isn't a tar file Files can read ({e}).", path.display())
}

fn tar_open(path: &Path, k: Kind) -> Result<tar::Archive<Box<dyn Read>>, String> {
    let f = File::open(path).map_err(|e| format!("Couldn't open {}: {e}", path.display()))?;
    let r: Box<dyn Read> = if k == Kind::TarGz { Box::new(flate2::read::MultiGzDecoder::new(BufReader::new(f))) } else { Box::new(BufReader::new(f)) };
    Ok(tar::Archive::new(r))
}

fn tar_name<R: Read>(e: &tar::Entry<R>) -> Option<String> {
    let raw = e.path_bytes();
    clean(&decode_name(&raw))
}

/// Stands in for an entry that can't be opened: reading it gives the reason.
struct Unreadable(String);

impl Read for Unreadable {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other(self.0.clone()))
    }
}

/// Streams the files inside an archive whose names `want` accepts, in the archive's own order. `each` gets the
/// entry and its contents; returning Ok(false) stops.
pub fn for_each_file(path: &Path, want: &dyn Fn(&str) -> bool, each: &mut dyn FnMut(&Item, &mut dyn Read) -> Result<bool, String>) -> Result<(), String> {
    let k = kind(path).ok_or_else(|| format!("{} isn't an archive Files can open.", path.display()))?;
    match k {
        Kind::Zip => {
            let mut z = open(path)?;
            for it in items(&mut z) {
                if it.dir || !want(&it.name) {
                    continue;
                }
                let Some(i) = it.index else { continue };
                // An entry that can't be read (encrypted, unknown method) fails on its own, not the whole archive.
                let go_on = match z.by_index(i) {
                    Ok(mut f) => each(&it, &mut f)?,
                    Err(e) => each(&it, &mut Unreadable(e.to_string()))?,
                };
                if !go_on {
                    break;
                }
            }
        }
        Kind::SevenZ => {
            let all = all_items(path)?;
            let mut r = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty()).map_err(|e| format!("{} isn't a 7z file Files can read ({e}).", path.display()))?;
            let mut failed: Option<String> = None;
            let res = r.for_each_entries_with_decision(|e, rd| {
                use sevenz_rust2::EntryDecision::*;
                if e.is_directory {
                    return Ok(Continue);
                }
                let Some(name) = clean(&e.name) else { return Ok(Continue) };
                if !want(&name) {
                    return Ok(Continue);
                }
                let it = all.iter().find(|x| !x.dir && x.name == name).cloned().unwrap_or(Item { name, dir: false, size: e.size, modified: 0.0, index: None });
                match each(&it, rd) {
                    Ok(true) => Ok(Continue),
                    Ok(false) => Ok(Stop),
                    Err(x) => {
                        failed = Some(x);
                        Ok(Stop)
                    }
                }
            });
            if let Some(x) = failed {
                return Err(x);
            }
            res.map_err(|e| format!("Couldn't read {} ({e}).", path.display()))?;
        }
        _ => {
            let mut t = tar_open(path, k)?;
            for e in t.entries().map_err(|e| tar_err(path, e))? {
                let mut e = e.map_err(|e| tar_err(path, e))?;
                if !e.header().entry_type().is_file() {
                    continue;
                }
                let Some(name) = tar_name(&e) else { continue };
                if !want(&name) {
                    continue;
                }
                let h = e.header();
                let it = Item { name, dir: false, size: h.size().unwrap_or(0), modified: h.mtime().map(|t| t as f64 * 1000.0).unwrap_or(0.0), index: None };
                if !each(&it, &mut e)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// What is directly inside `inner` ("" = the top of the ZIP).
pub fn list(zip: &Path, inner: &str) -> Result<Vec<Item>, String> {
    let all = all_items(zip)?;
    if !inner.is_empty() && !all.iter().any(|it| it.dir && it.name.eq_ignore_ascii_case(inner)) {
        return Err(format!("“{inner}” isn't in {}.", zip.display()));
    }
    let prefix = if inner.is_empty() { String::new() } else { format!("{}/", inner.to_lowercase()) };
    Ok(all
        .iter()
        .cloned()
        .filter(|it| {
            let l = it.name.to_lowercase();
            l.starts_with(&prefix) && !l[prefix.len()..].is_empty() && !l[prefix.len()..].contains('/')
        })
        .collect())
}

pub fn stat(zip: &Path, inner: &str) -> Option<Item> {
    all_items(zip).ok()?.iter().find(|it| it.name.eq_ignore_ascii_case(inner)).cloned()
}

/// Streams the one file `inner` to `each`.
fn with_file(zip: &Path, inner: &str, each: &mut dyn FnMut(&Item, &mut dyn Read) -> Result<(), String>) -> Result<(), String> {
    let mut found = false;
    for_each_file(zip, &|n| n.eq_ignore_ascii_case(inner), &mut |it, r| {
        found = true;
        each(it, r).map(|_| false)
    })?;
    if found { Ok(()) } else { Err("That file isn't in the archive.".into()) }
}

/// The first `max` bytes of a file inside a ZIP.
pub fn read_head(zip: &Path, inner: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    with_file(zip, inner, &mut |_, r| r.take(max).read_to_end(&mut buf).map(|_| ()).map_err(|e| e.to_string()))?;
    Ok(buf)
}

/// Extracts one file to a temporary folder (for opening and previewing it) and returns where it went.
pub fn to_temp(zip: &Path, inner: &str) -> Result<PathBuf, String> {
    let it = all_items(zip)?.iter().find(|it| !it.dir && it.name.eq_ignore_ascii_case(inner)).cloned().ok_or("That file isn't in the archive.")?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&(zip.to_string_lossy().to_lowercase(), it.name.to_lowercase(), it.size, it.modified as u64), &mut h);
    let dir = std::env::temp_dir().join("Files-zip").join(format!("{:016x}", std::hash::Hasher::finish(&h)));
    let out = dir.join(it.name.rsplit('/').next().unwrap_or("file"));
    if out.metadata().is_ok_and(|m| m.len() == it.size) {
        return Ok(out);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut w = File::create(&out).map_err(|e| e.to_string())?;
    let r = with_file(zip, &it.name, &mut |_, f| std::io::copy(f, &mut w).map(|_| ()).map_err(|e| format!("Couldn't extract it: {e}")));
    if r.is_err() {
        drop(w);
        let _ = std::fs::remove_file(&out);
    }
    r.map(|_| out)
}

/// 7-Zip's command-line program, if 7-Zip is installed.
pub fn seven_zip() -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .map(|p| PathBuf::from(p).join("7-Zip").join("7z.exe"))
        .collect();
    if let Some(path) = std::env::var_os("PATH") {
        c.extend(std::env::split_paths(&path).map(|p| p.join("7z.exe")));
    }
    c.into_iter().find(|p| p.is_file())
}

/// Windows stores ZIP times as local wall-clock time; this turns one into Unix milliseconds.
fn zip_time_ms(t: zip::DateTime) -> f64 {
    let days = days_from_civil(t.year() as i64, t.month() as i64, t.day() as i64);
    let local = (days * 86400 + t.hour() as i64 * 3600 + t.minute() as i64 * 60 + t.second() as i64) as f64 * 1000.0;
    local - local_offset_ms(local)
}

/// A file's modified time as a ZIP time (local wall-clock time).
pub fn to_zip_time(t: std::time::SystemTime) -> zip::DateTime {
    let ms = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0);
    let local = ((ms + local_offset_ms(ms)) / 1000.0) as i64;
    let (days, secs) = (local.div_euclid(86400), local.rem_euclid(86400));
    let (y, m, d) = civil_from_days(days);
    zip::DateTime::from_date_and_time(y.clamp(1980, 2107) as u16, m as u8, d as u8, (secs / 3600) as u8, (secs % 3600 / 60) as u8, (secs % 60) as u8)
        .unwrap_or_default()
}

/// How far local time is ahead of UTC around this moment (Unix ms), in ms.
fn local_offset_ms(ms: f64) -> f64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
        let ticks = ((ms + 11_644_473_600_000.0) * 10_000.0) as u64;
        let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let mut local = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } != 0 {
            let l = ((local.dwHighDateTime as u64) << 32) | local.dwLowDateTime as u64;
            return (l as f64 - ticks as f64) / 10_000.0;
        }
    }
    let _ = ms;
    0.0
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip_and_names_are_safe() {
        for days in [0, 3653, 19000, 20425] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(clean("/a//b\\c.txt").as_deref(), Some("a/b/c.txt"));
        assert_eq!(clean("../evil"), None);
        assert_eq!(clean("C:/evil"), None);
        assert_eq!(decode_name("æøå.txt".as_bytes()), "æøå.txt");
    }

    fn make_tar(path: &Path, gz: bool) {
        let f = File::create(path).unwrap();
        let w: Box<dyn std::io::Write> = if gz { Box::new(flate2::write::GzEncoder::new(f, flate2::Compression::fast())) } else { Box::new(f) };
        let mut b = tar::Builder::new(w);
        for (name, body) in [("Mappe æøå/a.txt", &b"hello"[..]), ("Mappe æøå/sub/b.txt", &b"bbb"[..]), ("top.txt", &b"t"[..])] {
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_mtime(1_700_000_000);
            h.set_cksum();
            b.append_data(&mut h, name, body).unwrap();
        }
        b.into_inner().unwrap().flush().unwrap();
    }

    #[test]
    fn tar_and_tar_gz_open_like_folders() {
        use std::io::Write;
        let d = std::env::temp_dir().join(format!("files-tar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for (name, gz) in [("x.tar", false), ("x.tar.gz", true)] {
            let p = d.join(name);
            make_tar(&p, gz);
            let _ = std::io::stdout().flush();
            let top: Vec<String> = list(&p, "").unwrap().into_iter().map(|i| i.name).collect();
            assert_eq!(top, vec!["Mappe æøå", "top.txt"], "{name}");
            let inner = list(&p, "Mappe æøå").unwrap();
            assert_eq!(inner.iter().map(|i| (i.name.as_str(), i.dir)).collect::<Vec<_>>(), vec![("Mappe æøå/a.txt", false), ("Mappe æøå/sub", true)]);
            assert_eq!(inner[0].size, 5);
            assert_eq!(inner[0].modified, 1_700_000_000_000.0);
            let s = format!("{}\\Mappe æøå\\sub\\b.txt", p.display());
            let (z, i) = split(&s).unwrap();
            assert_eq!((z, i.as_str()), (p.clone(), "Mappe æøå/sub/b.txt"));
            assert_eq!(read_head(&p, "Mappe æøå/a.txt", 3).unwrap(), b"hel");
            assert_eq!(std::fs::read(to_temp(&p, "top.txt").unwrap()).unwrap(), b"t");
            assert!(read_head(&p, "missing.txt", 3).is_err());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Needs 7-Zip to make the test file; skipped without it.
    #[test]
    fn seven_z_opens_like_a_folder() {
        let Some(sz) = seven_zip() else { return };
        let d = std::env::temp_dir().join(format!("files-7z-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src/Mappe æøå/sub")).unwrap();
        std::fs::write(d.join("src/Mappe æøå/a.txt"), b"hello").unwrap();
        std::fs::write(d.join("src/Mappe æøå/sub/b.txt"), b"bbb").unwrap();
        std::fs::write(d.join("src/top.txt"), vec![b'x'; 100_000]).unwrap();
        let p = d.join("x.7z");
        let ok = std::process::Command::new(&sz).current_dir(d.join("src")).args(["a", "-bso0", "-bsp0"]).arg(&p).arg("*").status().unwrap().success();
        assert!(ok);
        let top: Vec<String> = list(&p, "").unwrap().into_iter().map(|i| i.name).collect();
        assert!(top.contains(&"Mappe æøå".to_string()) && top.contains(&"top.txt".to_string()), "{top:?}");
        assert_eq!(read_head(&p, "Mappe æøå/sub/b.txt", 10).unwrap(), b"bbb");
        assert_eq!(std::fs::read(to_temp(&p, "top.txt").unwrap()).unwrap().len(), 100_000);
        // A ZIP with one password-protected file: the other files still come out.
        let z = d.join("mixed.zip");
        let src = d.join("src");
        assert!(std::process::Command::new(&sz).current_dir(&src).args(["a", "-tzip", "-pX", "-bso0", "-bsp0"]).arg(&z).arg("top.txt").status().unwrap().success());
        assert!(std::process::Command::new(&sz).current_dir(&src).args(["a", "-tzip", "-bso0", "-bsp0"]).arg(&z).arg("Mappe æøå").status().unwrap().success());
        let mut got = vec![];
        for_each_file(&z, &|_| true, &mut |it, r| {
            let mut buf = vec![];
            got.push((it.name.clone(), r.read_to_end(&mut buf).is_ok()));
            Ok(true)
        })
        .unwrap();
        got.sort();
        assert_eq!(got, vec![("Mappe æøå/a.txt".to_string(), true), ("Mappe æøå/sub/b.txt".to_string(), true), ("top.txt".to_string(), false)]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
