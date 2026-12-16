//! Deleting what Windows normally won't: paths over 260 characters, names ending in a dot or space (both via
//! `\\?\` paths), read-only items, and links (removed, never followed). Locked files are reported, so the
//! window can offer "Who is using this?".

use serde::Serialize;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub path: String,
    pub reason: String,
    /// Open in another program.
    pub locked: bool,
}

/// `C:\x` → `\\?\C:\x`, `\\server\share\x` → `\\?\UNC\server\share\x`. Windows then takes the path as it is:
/// no 260-character limit, and "name." or "name " keep their dot or space.
pub fn verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if !cfg!(windows) || s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        return p.to_path_buf();
    }
    let s = s.replace('/', "\\");
    if let Some(unc) = s.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{unc}"))
    } else if s.len() >= 2 && s.as_bytes()[1] == b':' {
        PathBuf::from(format!(r"\\?\{s}"))
    } else {
        p.to_path_buf()
    }
}

/// The path without `\\?\`, as the window shows it.
fn plain(p: &Path) -> String {
    let s = p.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    }
}

fn reason(e: &io::Error) -> (String, bool) {
    match e.raw_os_error() {
        Some(32) | Some(33) => ("It’s open in another program.".into(), true),
        Some(5) => ("Windows refused access. It may need administrator rights, or belong to another user.".into(), false),
        Some(1920) | Some(1921) => ("The link can't be followed, and Windows refused to remove it.".into(), false),
        _ => (e.to_string(), false),
    }
}

fn clear_readonly(p: &Path, md: &std::fs::Metadata) {
    let mut perm = md.permissions();
    if perm.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = std::fs::set_permissions(p, perm);
    }
}

#[cfg(windows)]
fn is_reparse(md: &std::fs::Metadata) -> bool {
    std::os::windows::fs::MetadataExt::file_attributes(md) & 0x400 != 0
}
#[cfg(not(windows))]
fn is_reparse(md: &std::fs::Metadata) -> bool {
    md.file_type().is_symlink()
}

/// Removes `p` and everything inside. Returns true when it's gone; failures are added to `fails`.
fn rm(p: &Path, fails: &mut Vec<Failure>) -> bool {
    let md = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
        Err(e) => {
            let (reason, locked) = reason(&e);
            fails.push(Failure { path: plain(p), reason, locked });
            return false;
        }
    };
    let before = fails.len();
    if md.is_dir() && !is_reparse(&md) {
        match std::fs::read_dir(p) {
            Ok(rd) => {
                for e in rd.flatten() {
                    rm(&e.path(), fails);
                }
            }
            Err(e) => {
                let (reason, locked) = reason(&e);
                fails.push(Failure { path: plain(p), reason, locked });
                return false;
            }
        }
        if fails.len() > before {
            return false; // something inside stays, so the folder does too
        }
    }
    clear_readonly(p, &md);
    let mut last = None;
    // A file that was just deleted can keep its folder "not empty" for a moment.
    for attempt in 0..6 {
        let r = if md.is_dir() || (is_reparse(&md) && std::fs::metadata(p).map(|m| m.is_dir()).unwrap_or(md.is_dir())) {
            std::fs::remove_dir(p)
        } else {
            std::fs::remove_file(p)
        };
        match r {
            Ok(()) => return true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
            Err(e) => {
                let retry = matches!(e.raw_os_error(), Some(145) | Some(5)) && attempt < 5;
                last = Some(e);
                if !retry {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
        }
    }
    if let Some(e) = last {
        let (reason, locked) = reason(&e);
        fails.push(Failure { path: plain(p), reason, locked });
    }
    false
}

/// Whether a program has this open in a way that keeps it from being moved or deleted. Asks Windows for the right
/// to delete it, without doing so and without reading it.
#[cfg(windows)]
pub fn held(p: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x1_0000;
    const BACKUP_SEMANTICS_AND_OPEN_REPARSE_POINT: u32 = 0x0200_0000 | 0x0020_0000;
    let r = std::fs::OpenOptions::new().access_mode(DELETE).share_mode(7).custom_flags(BACKUP_SEMANTICS_AND_OPEN_REPARSE_POINT).open(p);
    matches!(r, Err(e) if matches!(e.raw_os_error(), Some(32) | Some(33)))
}
#[cfg(not(windows))]
pub fn held(_: &Path) -> bool {
    false
}

/// What a program has open: this item, or the first such file or folder inside it (looks at up to 5,000).
pub fn in_use(p: &Path) -> Option<PathBuf> {
    let mut stack = vec![verbatim(p)];
    let mut seen = 0;
    while let Some(p) = stack.pop() {
        let md = std::fs::symlink_metadata(&p).ok()?;
        // A folder with an open file in it counts as held too; the file inside is the better answer.
        if md.is_dir() && !is_reparse(&md) {
            let inside = std::fs::read_dir(&p).map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>()).unwrap_or_default();
            for c in &inside {
                seen += 1;
                if seen > 5000 {
                    return None;
                }
                if c.symlink_metadata().is_ok_and(|m| !m.is_dir()) && held(c) {
                    return Some(PathBuf::from(plain(c)));
                }
            }
            stack.extend(inside.into_iter().filter(|c| c.symlink_metadata().is_ok_and(|m| m.is_dir() && !is_reparse(&m))));
        }
        if held(&p) {
            return Some(PathBuf::from(plain(&p)));
        }
    }
    None
}

/// Deletes `paths` permanently, as far as Windows allows. Returns what couldn't be deleted.
pub fn delete(paths: &[String]) -> Vec<Failure> {
    let mut fails = Vec::new();
    for p in paths {
        rm(&verbatim(Path::new(p)), &mut fails);
    }
    fails
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn deletes_the_undeletable() {
        let base = std::env::temp_dir().join(format!("files-forcedel-{}", std::process::id()));
        let vb = verbatim(&base);
        let _ = std::fs::remove_dir_all(&vb);
        // A path well over 260 characters.
        let mut deep = vb.clone();
        for i in 0..12 {
            deep.push(format!("a-rather-long-folder-name-number-{i:02}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("deep file.txt"), "x").unwrap();
        assert!(plain(&deep.join("deep file.txt")).len() > 300);
        // Read-only file and a name ending in a dot and one ending in a space.
        let ro = vb.join("readonly.txt");
        std::fs::write(&ro, "x").unwrap();
        let mut perm = std::fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&ro, perm).unwrap();
        std::fs::write(vb.join("dot."), "x").unwrap();
        std::fs::create_dir(vb.join("space ")).unwrap();
        std::fs::write(vb.join("space ").join("inside.txt"), "x").unwrap();
        // A locked file: open without sharing.
        use std::os::windows::fs::OpenOptionsExt;
        let locked = vb.join("locked.txt");
        std::fs::write(&locked, "x").unwrap();
        let hold = std::fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();
        let fails = delete(&[base.to_string_lossy().into_owned()]);
        assert_eq!(fails.len(), 1, "{fails:?}");
        assert!(fails[0].locked && fails[0].path.ends_with("locked.txt"));
        assert!(!ro.exists() && !vb.join("dot.").exists() && !vb.join("space ").exists() && !deep.exists());
        drop(hold);
        assert!(delete(&[base.to_string_lossy().into_owned()]).is_empty());
        assert!(!vb.exists());
    }

    #[test]
    fn makes_verbatim_paths() {
        assert_eq!(verbatim(Path::new(r"C:\x\a.")), PathBuf::from(r"\\?\C:\x\a."));
        assert_eq!(verbatim(Path::new(r"\\nas\share\x")), PathBuf::from(r"\\?\UNC\nas\share\x"));
        assert_eq!(plain(Path::new(r"\\?\UNC\nas\share\x")), r"\\nas\share\x");
    }
}
