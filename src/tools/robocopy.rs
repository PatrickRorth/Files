//! Copy or move with Windows' Robocopy: builds the command lines from simple options, runs them one by one,
//! and turns Robocopy's output into progress, a short summary and a list of errors.

use super::jobs::{cancelled, Reporter};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::AtomicBool;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    pub sources: Vec<String>,
    pub dest: String,
    /// Move instead of copy (the source is removed after copying).
    pub mov: bool,
    pub subdirs: bool,
    /// Make each destination folder an exact copy: also deletes files there that aren't in the source.
    pub mirror: bool,
    /// Don't overwrite files that are newer in the destination (/XO).
    pub skip_older: bool,
    /// 0 = Robocopy's default (one thread).
    pub threads: u32,
    pub retries: u32,
    pub wait: u32,
    /// Copy NTFS permissions too (/COPY:DATS).
    pub keep_security: bool,
    /// Keep folder dates (/DCOPY:T).
    pub dir_times: bool,
    /// Patterns separated by ; or , (for example "*.tmp; *.bak").
    pub exclude_files: String,
    pub exclude_dirs: String,
    /// Restartable mode for big files over unstable networks (/Z).
    pub restartable: bool,
    /// Only list what would happen (/L).
    pub test_only: bool,
    /// Append Robocopy's own log to this file.
    pub log: String,
}

/// One Robocopy run: a folder, or the files picked from one folder.
#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub args: Vec<String>,
    /// The command as you could type it in a terminal.
    pub command: String,
}

#[derive(Serialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    /// Files Robocopy copied, moved or (in test mode) would copy.
    pub files: u64,
    pub bytes: u64,
    pub error_count: u64,
    /// The first errors, each with Windows' explanation.
    pub errors: Vec<String>,
    /// Robocopy's exit codes OR'ed together: 1 copied, 2 extra files, 4 mismatches, 8 failures, 16 fatal.
    pub exit_code: i32,
    pub cancelled: bool,
    pub test_only: bool,
}

/// Robocopy wants folders without a trailing backslash, except a drive root like C:\.
fn clean(p: &str) -> String {
    let t = p.trim().trim_end_matches(['\\', '/']);
    if t.len() == 2 && t.ends_with(':') {
        format!("{t}\\")
    } else {
        t.to_string()
    }
}

fn patterns(s: &str) -> Vec<String> {
    s.split([';', ',', '\n']).map(str::trim).filter(|p| !p.is_empty()).map(String::from).collect()
}

fn inside(child: &str, parent: &str) -> bool {
    let (c, p) = (child.to_lowercase(), parent.to_lowercase());
    c == p || c.starts_with(&format!("{}\\", p.trim_end_matches('\\')))
}

fn quote(a: &str) -> String {
    if a.contains([' ', '\t']) {
        format!("\"{a}\"")
    } else {
        a.to_string()
    }
}

/// The flags shared by every run, in the order a person would write them.
fn common_flags(o: &Options) -> Vec<String> {
    let mut f = vec![format!("/R:{}", o.retries), format!("/W:{}", o.wait)];
    if o.threads > 0 {
        f.push(format!("/MT:{}", o.threads.min(128)));
    }
    if o.skip_older {
        f.push("/XO".into());
    }
    if o.keep_security {
        f.push("/COPY:DATS".into());
    }
    if o.dir_times {
        f.push("/DCOPY:T".into());
    }
    let xf = patterns(&o.exclude_files);
    if !xf.is_empty() {
        f.push("/XF".into());
        f.extend(xf);
    }
    let xd = patterns(&o.exclude_dirs);
    if !xd.is_empty() {
        f.push("/XD".into());
        f.extend(xd);
    }
    if o.restartable {
        f.push("/Z".into());
    }
    if o.test_only {
        f.push("/L".into());
    }
    if !o.log.trim().is_empty() {
        f.push(format!("/UNILOG+:{}", o.log.trim()));
        f.push("/TEE".into());
    }
    // Output Files can read in any Windows language: full paths and sizes, no headers or percentages.
    f.extend(["/FP", "/BYTES", "/NC", "/NDL", "/NP", "/NJH", "/NJS"].map(String::from));
    f
}

/// Turns the options into Robocopy runs. Folders go to `dest\<folder name>`; files are grouped by their folder.
pub fn plan(o: &Options) -> Result<Vec<Step>, String> {
    let dest = clean(&o.dest);
    if dest.is_empty() {
        return Err("Choose where to copy to.".into());
    }
    if o.sources.is_empty() {
        return Err("Choose what to copy.".into());
    }
    if o.mirror && o.mov {
        return Err("Mirror can't be combined with move. Choose copy, or turn Mirror off.".into());
    }
    let common = common_flags(o);
    let mut steps: Vec<Step> = Vec::new();
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for s in &o.sources {
        let src = clean(s);
        let p = Path::new(&src);
        if !p.exists() {
            return Err(format!("Files can't find “{src}”."));
        }
        if p.is_dir() {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| src.trim_end_matches(['\\', ':']).to_string());
            let to = format!("{}\\{}", dest.trim_end_matches('\\'), name);
            if inside(&dest, &src) {
                return Err(format!("“{name}” can't be copied into itself. Choose a destination outside it."));
            }
            let mut args = vec![src.clone(), to];
            if o.mirror {
                args.push("/MIR".into());
            } else if o.subdirs {
                args.push("/E".into());
            }
            if o.mov {
                args.push(if o.subdirs { "/MOVE" } else { "/MOV" }.into());
            }
            args.extend(common.iter().cloned());
            steps.push(Step { command: command(&args), args });
        } else {
            let parent = p.parent().map(|x| clean(&x.to_string_lossy())).unwrap_or_default();
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if parent.eq_ignore_ascii_case(&dest) && !o.test_only {
                return Err(format!("“{name}” is already in that folder."));
            }
            match groups.iter_mut().find(|(g, _)| g.eq_ignore_ascii_case(&parent)) {
                Some((_, names)) => names.push(name),
                None => groups.push((parent, vec![name])),
            }
        }
    }
    for (parent, names) in groups {
        let mut args = vec![parent, dest.clone()];
        args.extend(names);
        if o.mov {
            args.push("/MOV".into());
        }
        args.extend(common.iter().cloned());
        steps.push(Step { command: command(&args), args });
    }
    Ok(steps)
}

fn command(args: &[String]) -> String {
    std::iter::once("robocopy".to_string()).chain(args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ")
}

/// Rough size of the job, so progress can show a bar. Exclusions and skipped files make the real number smaller.
fn estimate(o: &Options, flag: &AtomicBool) -> (u64, u64) {
    let (mut files, mut bytes) = (0u64, 0u64);
    for s in &o.sources {
        let p = Path::new(s);
        let Ok(m) = std::fs::symlink_metadata(p) else { continue };
        if !m.is_dir() {
            files += 1;
            bytes += m.len();
            continue;
        }
        let mut stack = vec![p.to_path_buf()];
        while let Some(d) = stack.pop() {
            if cancelled(flag) {
                return (files, bytes);
            }
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    if (o.subdirs || o.mirror) && !ft.is_symlink() {
                        stack.push(e.path());
                    }
                } else if let Ok(m) = e.metadata() {
                    files += 1;
                    bytes += m.len();
                }
            }
        }
    }
    (files, bytes)
}

/// A file line from Robocopy (with /FP /BYTES /NC): size, tab, full path.
fn file_line(line: &str) -> Option<(u64, &str)> {
    let mut parts = line.split('\t').map(str::trim).filter(|s| !s.is_empty());
    let size = parts.next()?.parse::<u64>().ok()?;
    let path = parts.next()?;
    if parts.next().is_some() || !(path.contains('\\') || path.contains('/')) {
        return None;
    }
    Some((size, path))
}

/// Error lines start with a timestamp like "2026/12/02 13:05:11", whatever language Windows uses.
fn error_line(line: &str) -> bool {
    let b = line.trim_start().as_bytes();
    b.len() > 20 && b[4] == b'/' && b[7] == b'/' && b[10] == b' ' && b[13] == b':' && b[16] == b':' && b[..4].iter().all(u8::is_ascii_digit)
}

/// Robocopy writes in the console's OEM code page (æøå would come out broken as UTF-8).
#[cfg(windows)]
pub fn decode(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let n = MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, std::ptr::null_mut(), 0);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut w = vec![0u16; n as usize];
        MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, w.as_mut_ptr(), n);
        String::from_utf16_lossy(&w)
    }
}

#[cfg(windows)]
pub fn run(o: &Options, flag: &AtomicBool, rep: &mut Reporter) -> Result<Summary, String> {
    use std::io::BufRead;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let steps = plan(o)?;
    // /UNILOG+ only writes Unicode into a file that already starts with a UTF-16 mark; a new file gets
    // the old OEM code page and names like "æøå" come out broken.
    let log = o.log.trim();
    if !log.is_empty() && std::fs::metadata(log).map(|m| m.len() == 0).unwrap_or(true) {
        let _ = std::fs::write(log, [0xFF, 0xFE]);
    }
    rep.report(0, 0, "Counting files…");
    let (_, total) = estimate(o, flag);
    let mut sum = Summary { test_only: o.test_only, ..Default::default() };
    for step in steps {
        if cancelled(flag) {
            sum.cancelled = true;
            break;
        }
        let mut child = Command::new("robocopy.exe")
            .args(&step.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Couldn't start Robocopy: {e}"))?;
        let out = child.stdout.take().ok_or("Couldn't read Robocopy's output.")?;
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(out);
            let mut buf = Vec::new();
            while r.read_until(b'\n', &mut buf).map(|n| n > 0).unwrap_or(false) {
                if tx.send(decode(&buf).trim_end().to_string()).is_err() {
                    break;
                }
                buf.clear();
            }
        });
        let mut last_error: Option<usize> = None;
        let mut killed = false;
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    if let Some((size, path)) = file_line(&line) {
                        sum.files += 1;
                        sum.bytes += size;
                        last_error = None;
                        let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
                        rep.report(sum.bytes.min(total), total.max(sum.bytes), name);
                    } else if error_line(&line) {
                        sum.error_count += 1;
                        last_error = None;
                        if sum.errors.len() < 200 {
                            // Drop the timestamp; keep "ERROR 5 (0x00000005) Copying File C:\…".
                            sum.errors.push(line.trim_start().get(20..).unwrap_or(&line).trim().to_string());
                            last_error = Some(sum.errors.len() - 1);
                        }
                    } else if let Some(i) = last_error.take() {
                        // The line after an error is Windows' explanation, like "Access is denied."
                        let l = line.trim();
                        if !l.is_empty() {
                            sum.errors[i] = format!("{} — {l}", sum.errors[i]);
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancelled(flag) && !killed {
                        let _ = child.kill();
                        killed = true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        if killed {
            sum.cancelled = true;
            break;
        }
        sum.exit_code |= status.code().unwrap_or(16);
    }
    rep.report(total.max(sum.bytes), total.max(sum.bytes), "");
    Ok(sum)
}

#[cfg(not(windows))]
pub fn run(_: &Options, _: &AtomicBool, _: &mut Reporter) -> Result<Summary, String> {
    Err("Robocopy needs Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(sources: &[&str], dest: &str) -> Options {
        Options { sources: sources.iter().map(|s| s.to_string()).collect(), dest: dest.into(), subdirs: true, retries: 2, wait: 5, ..Default::default() }
    }

    #[test]
    fn parses_output_lines() {
        assert_eq!(file_line("\t\t\t        1234\tC:\\a b\\file.txt"), Some((1234, "C:\\a b\\file.txt")));
        assert_eq!(file_line("\t   Total    Copied   Skipped"), None);
        assert!(error_line("2026/12/02 13:05:11 ERROR 5 (0x00000005) Copying File C:\\x"));
        assert!(!error_line("Waiting 5 seconds... Retrying..."));
    }

    #[test]
    fn plans_folders_and_files() {
        let d = std::env::temp_dir().join(format!("files-robo-plan-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Src")).unwrap();
        std::fs::write(d.join("a.txt"), b"a").unwrap();
        std::fs::write(d.join("b c.txt"), b"b").unwrap();
        let base = d.to_string_lossy().to_string();
        let mut o = opts(&[&format!("{base}\\Src\\"), &format!("{base}\\a.txt"), &format!("{base}\\b c.txt")], "D:\\Backup\\");
        o.mov = true;
        o.exclude_files = "*.tmp; *.bak".into();
        let steps = plan(&o).unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].args[..4], [format!("{base}\\Src"), "D:\\Backup\\Src".to_string(), "/E".into(), "/MOVE".into()]);
        assert!(steps[0].args.windows(3).any(|w| w == ["/XF", "*.tmp", "*.bak"]));
        assert_eq!(steps[1].args[..5], [base.clone(), "D:\\Backup".to_string(), "a.txt".into(), "b c.txt".into(), "/MOV".into()]);
        assert!(steps[1].command.contains("\"b c.txt\""));
        o.mirror = true;
        assert!(plan(&o).is_err(), "mirror + move must be refused");
        o.mirror = false;
        o.mov = false;
        o.dest = format!("{base}\\Src\\Inner");
        assert!(plan(&o).is_err(), "a folder can't be copied into itself");
        std::fs::remove_dir_all(&d).ok();
    }

    #[cfg(windows)]
    #[test]
    fn copies_and_moves_for_real() {
        let d = std::env::temp_dir().join(format!("files-robo-run-{}", std::process::id()));
        let src = d.join("Src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("one.txt"), b"12345").unwrap();
        std::fs::write(src.join("sub").join("æøå.txt"), b"abc").unwrap();
        std::fs::write(src.join("skip.tmp"), b"x").unwrap();
        let out = d.join("Out");
        let flag = AtomicBool::new(false);
        let mut rep = Reporter::new(None, 0);
        let mut o = opts(&[src.to_str().unwrap()], out.to_str().unwrap());
        o.exclude_files = "*.tmp".into();

        o.test_only = true;
        let s = run(&o, &flag, &mut rep).unwrap();
        assert_eq!(s.files, 2, "{s:?}");
        assert!(!out.join("Src").exists(), "test mode must not copy");

        o.test_only = false;
        let s = run(&o, &flag, &mut rep).unwrap();
        assert_eq!((s.files, s.bytes, s.error_count), (2, 8, 0), "{s:?}");
        assert!(s.exit_code < 8);
        assert_eq!(std::fs::read(out.join("Src").join("sub").join("æøå.txt")).unwrap(), b"abc");
        assert!(!out.join("Src").join("skip.tmp").exists());

        let moved = d.join("Moved");
        let mut m = opts(&[src.join("one.txt").to_str().unwrap()], moved.to_str().unwrap());
        m.mov = true;
        let s = run(&m, &flag, &mut rep).unwrap();
        assert_eq!(s.files, 1, "{s:?}");
        assert!(moved.join("one.txt").exists() && !src.join("one.txt").exists());
        std::fs::remove_dir_all(&d).ok();
    }
}
