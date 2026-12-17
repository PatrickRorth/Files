//! Moving items to the Recycle Bin, and finding out why when some of them stay: open in a program (and which), or
//! something the Recycle Bin can't take. Only the second kind may be offered for permanent deletion.

use crate::forcedel::{self, verbatim};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Left {
    pub path: String,
    /// Open in a program: closing it there is the way to delete this.
    pub in_use: bool,
    /// What is open: the item itself, or something inside the folder.
    pub file: String,
    /// The programs that have it open, when Windows knows.
    pub programs: Vec<String>,
    pub reason: String,
}

pub const NO_BIN: &str = "There is no Recycle Bin on this drive.";

/// Whether things deleted from here go to a Recycle Bin. Windows has none on network drives and USB sticks: told to
/// recycle something there, it deletes it for good and reports success, so this has to be asked first.
pub fn has_bin(path: &Path) -> bool {
    has_bin_in(path.parent().unwrap_or(path))
}

fn has_bin_in(dir: &Path) -> bool {
    if let Ok(t) = std::env::var("FILES_TEST_NO_BIN") {
        if dir.starts_with(&t) {
            return false;
        }
    }
    // A share is known by its name, without asking the server anything.
    if is_remote_path(&dir.to_string_lossy()) {
        return false;
    }
    // The real place: a folder on C: can be a link to a server, and H: is a share.
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let real = real.to_string_lossy().replace('/', "\\");
    let p = real.strip_prefix(r"\\?\").unwrap_or(&real);
    if p.starts_with(r"\\") || p.get(..4).is_some_and(|s| s.eq_ignore_ascii_case(r"UNC\")) {
        return false;
    }
    drive_has_bin(p)
}

#[cfg(windows)]
fn drive_has_bin(p: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const REMOVABLE: u32 = 2;
    const REMOTE: u32 = 4;
    const CDROM: u32 = 5;
    let Some(root) = p.get(..2).filter(|r| r.ends_with(':')).map(|r| format!("{r}\\")) else { return true };
    match unsafe { GetDriveTypeW(crate::wide(&root).as_ptr()) } {
        REMOTE | CDROM => false,
        REMOVABLE => Path::new(&root).join("$RECYCLE.BIN").exists(),
        _ => true,
    }
}
#[cfg(not(windows))]
fn drive_has_bin(_: &str) -> bool {
    true
}

/// On a network drive or share (where the server decides who may change what).
pub fn is_remote_path(p: &str) -> bool {
    let p = p.replace('/', "\\");
    let p = p.strip_prefix(r"\\?\").unwrap_or(&p);
    if p.starts_with(r"\\") || p.get(..4).is_some_and(|s| s.eq_ignore_ascii_case(r"UNC\")) {
        return true;
    }
    #[cfg(windows)]
    if let Some(root) = p.get(..2).filter(|r| r.ends_with(':')) {
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        return unsafe { GetDriveTypeW(crate::wide(&format!("{root}\\")).as_ptr()) } == 4;
    }
    false
}

/// Moves one item to the Recycle Bin, or fails without touching it when there is none.
pub fn bin(p: &Path) -> Result<(), String> {
    if !has_bin(p) {
        return Err(NO_BIN.into());
    }
    trash::delete(p).map_err(|e| e.to_string())
}

/// Moves `paths` to the Recycle Bin. Returns what stayed; empty when everything moved.
pub fn recycle(paths: &[String]) -> Vec<Left> {
    let mut dirs = std::collections::HashMap::new();
    let (paths, no_bin): (Vec<&String>, Vec<&String>) = paths.iter().partition(|p| {
        let dir = Path::new(p.as_str()).parent().unwrap_or(Path::new(p.as_str())).to_path_buf();
        *dirs.entry(dir).or_insert_with_key(|d| has_bin_in(d))
    });
    let mut left: Vec<Left> = no_bin.iter().map(|p| Left { path: p.to_string(), in_use: false, file: p.to_string(), programs: Vec::new(), reason: NO_BIN.into() }).collect();
    if paths.is_empty() || trash::delete_all(&paths).is_ok() {
        return left;
    }
    let there = |p: &&String| std::fs::symlink_metadata(verbatim(Path::new(p))).is_ok();
    for p in paths.into_iter().filter(there) {
        // A virus scanner or OneDrive often has a file open for just a moment, so one more try, and each on its own:
        // one item that can't be moved shouldn't keep the others.
        if forcedel::in_use(Path::new(p)).is_some() {
            std::thread::sleep(Duration::from_millis(300));
        }
        let Err(e) = trash::delete_all([p]) else { continue };
        if !there(&p) {
            continue;
        }
        left.push(explain(p, &e));
    }
    left
}

fn explain(path: &str, e: &trash::Error) -> Left {
    let code = match e {
        trash::Error::Os { code, .. } => *code as u32,
        _ => 0,
    };
    let found = forcedel::in_use(Path::new(path));
    // COPYENGINE_E_SHARING_VIOLATION_SRC and the plain Windows sharing and lock violations. The file may have been
    // closed since, but it is still no reason to delete it for good.
    let in_use = found.is_some() || matches!(code, 0x8027_0027 | 0x8007_0020 | 0x8007_0021);
    let file = found.unwrap_or_else(|| PathBuf::from(path)).to_string_lossy().into_owned();
    let programs = if in_use { programs(&file) } else { Vec::new() };
    let reason = match code {
        _ if in_use && programs.is_empty() => "It’s open in another program.",
        _ if in_use => "",
        0x8027_0036 | 0x8027_003A => NO_BIN,
        0x8027_0037 => "It’s too big for the Recycle Bin.",
        0x8027_001D | 0x8027_0038 => "Its path is too long for the Recycle Bin.",
        0x8027_0021 | 0x8027_0002 | 0x8007_0005 => "Windows refused access. It may need administrator rights, or belong to another user.",
        _ => "Windows couldn’t move it to the Recycle Bin. That happens with very long paths and names ending in a dot or space.",
    };
    let reason = if reason.is_empty() { format!("Open in {}.", programs.join(", ")) } else { reason.into() };
    Left { path: path.into(), in_use, file, programs, reason }
}

/// Names of the programs that have this file open. Empty when Windows can't tell, as for folders.
pub fn programs(file: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for l in crate::tools::locks::who_locks(file).unwrap_or_default() {
        let exe = Path::new(&l.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let n = if l.is_self { "Files itself".into() } else if l.name.is_empty() { exe } else { l.name };
        if !n.is_empty() && !names.contains(&n) {
            names.push(n);
        }
    }
    names
}

/// One sentence for what stayed, for places that only show a message.
pub fn message(left: &[Left]) -> String {
    let Some(l) = left.iter().find(|l| l.in_use).or(left.first()) else { return String::new() };
    let name = |p: &str| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string());
    let more = if left.len() > 1 { format!(" ({} more stayed too.)", left.len() - 1) } else { String::new() };
    if !l.in_use {
        return format!("“{}” stayed. {}{more}", name(&l.path), l.reason);
    }
    let by = if l.programs.is_empty() { "another program".into() } else { l.programs.join(", ") };
    format!("“{}” is open in {by}. Close it there, then try again.{more}", name(&l.file))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    /// Windows deletes for good there and says it went well, so nothing may reach it.
    #[test]
    fn a_network_path_has_no_bin() {
        assert!(!has_bin(Path::new(r"\\server.invalid\share\a.txt")) && !has_bin(Path::new(r"\\?\UNC\server.invalid\share\a.txt")));
        let here = std::env::temp_dir().join("a.txt");
        assert!(has_bin(&here) && has_bin(&forcedel::verbatim(&here)));
        let p = r"\\server.invalid\share\a.txt".to_string();
        let left = recycle(&[p.clone()]);
        assert_eq!((left.len(), left[0].reason.as_str(), left[0].in_use), (1, NO_BIN, false));
        assert_eq!(bin(Path::new(&p)), Err(NO_BIN.into()));
    }

    #[test]
    fn says_what_is_open_and_moves_the_rest() {
        let d = std::env::temp_dir().join(format!("files-recycle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("folder").join("sub")).unwrap();
        for f in ["free.txt", "open.txt", "folder/sub/plan.txt"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        let hold = |p: &str| std::fs::OpenOptions::new().read(true).share_mode(0).open(d.join(p)).unwrap();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();
        let (a, b) = (hold("open.txt"), hold("folder/sub/plan.txt"));
        assert!(forcedel::in_use(&d.join("free.txt")).is_none());
        let mut left = recycle(&[s("free.txt"), s("open.txt"), s("folder")]);
        left.sort_by(|a, b| b.path.cmp(&a.path));
        assert!(!d.join("free.txt").exists());
        assert!(d.join("open.txt").exists() && d.join("folder").join("sub").join("plan.txt").exists());
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.iter().all(|l| l.in_use && l.programs == ["Files itself"]), "{left:?}");
        assert!(left[1].file.ends_with("plan.txt"));
        assert!(message(&left).starts_with("“open.txt” is open in Files itself."), "{}", message(&left));
        drop((a, b));
        assert!(recycle(&[s("open.txt"), s("folder")]).is_empty());
        // Open for a moment only: it still goes, without a question.
        std::fs::write(d.join("short.txt"), "x").unwrap();
        let h = hold("short.txt");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(h);
        });
        assert!(recycle(&[s("short.txt")]).is_empty());
        std::fs::remove_dir_all(&d).unwrap();
        // Leave nothing in the real Recycle Bin.
        let mine = trash::os_limited::list().unwrap().into_iter().filter(|i| i.original_parent == d);
        trash::os_limited::purge_all(mine).unwrap();
    }
}
