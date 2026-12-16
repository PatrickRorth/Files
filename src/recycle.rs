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

/// Moves `paths` to the Recycle Bin. Returns what stayed; empty when everything moved.
pub fn recycle(paths: &[String]) -> Vec<Left> {
    if trash::delete_all(paths).is_ok() {
        return Vec::new();
    }
    let there = |p: &&String| std::fs::symlink_metadata(verbatim(Path::new(p))).is_ok();
    let mut left = Vec::new();
    for p in paths.iter().filter(there) {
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
        0x8027_0036 | 0x8027_003A => "There is no Recycle Bin on this drive.",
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
