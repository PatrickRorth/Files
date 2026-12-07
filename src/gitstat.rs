//! Git status for the open folder: the branch and a status letter for each item in it, from
//! `git status --porcelain`. Only runs when a `.git` is found in the folder or above it.

use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub root: String,
    /// Branch name, or "" when HEAD isn't on a branch.
    pub branch: String,
    pub detached: bool,
    pub ahead: u32,
    pub behind: u32,
    /// Item name (in the folder) → status: "C" conflict, "M" changed, "A" added, "U" new (untracked),
    /// "I" ignored. Folders get the strongest status of what's inside them.
    pub items: HashMap<String, String>,
    /// Set when the folder itself is untracked or ignored, so everything in it is too.
    pub all: String,
    /// How many files are changed, added, new or in conflict in the whole repository.
    pub changes: u32,
}

/// The repository root (the folder with `.git`) for `dir`, if any.
pub fn find_root(dir: &Path) -> Option<PathBuf> {
    let mut d = Some(dir);
    while let Some(p) = d {
        if p.join(".git").exists() {
            return Some(p.to_path_buf());
        }
        d = p.parent();
    }
    None
}

fn git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    out.status.success().then_some(out.stdout)
}

pub fn status(dir: &str) -> Option<Status> {
    let dir = Path::new(dir);
    let root = find_root(dir)?;
    // Not inside .git itself.
    if dir.components().any(|c| c.as_os_str().eq_ignore_ascii_case(".git")) {
        return None;
    }
    let out = git(dir, &["--no-optional-locks", "status", "--porcelain=v1", "-z", "-b", "--ignored"])?;
    let top = git(dir, &["rev-parse", "--show-toplevel"]).map(|b| String::from_utf8_lossy(&b).trim().replace('/', "\\"))?;
    let rel = dir.strip_prefix(&root).ok().map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    Some(parse(&out, &rel, &top))
}

fn rank(s: &str) -> u8 {
    match s {
        "C" => 5,
        "M" => 4,
        "A" => 3,
        "U" => 2,
        "I" => 1,
        _ => 0,
    }
}

/// Parses `git status --porcelain=v1 -z -b --ignored` output for the folder `rel` (relative to the repository
/// root, with `/`, "" for the root).
pub fn parse(out: &[u8], rel: &str, root: &str) -> Status {
    let mut st = Status { root: root.to_string(), branch: String::new(), detached: false, ahead: 0, behind: 0, items: HashMap::new(), all: String::new(), changes: 0 };
    let rel = rel.trim_matches('/').to_lowercase();
    let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };
    let mut parts = out.split(|&b| b == 0).map(|s| String::from_utf8_lossy(s).into_owned());
    while let Some(rec) = parts.next() {
        if rec.len() < 3 {
            continue;
        }
        let (xy, path) = rec.split_at(2);
        let path = &path[1..];
        if xy == "##" {
            branch_line(path, &mut st);
            continue;
        }
        let (x, y) = (xy.as_bytes()[0], xy.as_bytes()[1]);
        if x == b'R' || x == b'C' {
            parts.next(); // the old name
        }
        let code = match (x, y) {
            (b'?', b'?') => "U",
            (b'!', b'!') => "I",
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => "C",
            (b'A', b' ') => "A",
            _ => "M",
        };
        if code != "I" {
            st.changes += 1;
        }
        let lp = path.to_lowercase();
        let lp_dir = lp.trim_end_matches('/');
        // The open folder is inside an untracked or ignored folder.
        if (code == "U" || code == "I") && lp.ends_with('/') && !prefix.is_empty() && prefix.starts_with(&format!("{lp_dir}/")) {
            st.all = code.to_string();
            continue;
        }
        let Some(rest) = lp.strip_prefix(&prefix) else { continue };
        let rest_orig = &path[path.len() - rest.len()..];
        let name = rest_orig.split('/').next().unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let whole = rest.trim_end_matches('/') == name.to_lowercase();
        // A folder isn't "ignored" just because something inside it is.
        if code == "I" && !whole {
            continue;
        }
        let key = name.to_lowercase();
        let e = st.items.entry(key).or_default();
        if rank(code) > rank(e) {
            *e = code.to_string();
        }
    }
    st
}

fn branch_line(s: &str, st: &mut Status) {
    // "main...origin/main [ahead 1, behind 2]", "No commits yet on main", "HEAD (no branch)"
    if let Some(b) = s.strip_prefix("No commits yet on ") {
        st.branch = b.trim().to_string();
        return;
    }
    if s.starts_with("HEAD (no branch)") {
        st.detached = true;
        return;
    }
    let (head, info) = match s.find(" [") {
        Some(i) => (&s[..i], &s[i + 2..]),
        None => (s, ""),
    };
    st.branch = head.split("...").next().unwrap_or("").to_string();
    for part in info.trim_end_matches(']').split(", ") {
        if let Some(n) = part.strip_prefix("ahead ") {
            st.ahead = n.parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            st.behind = n.parse().unwrap_or(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(recs: &[&str]) -> Vec<u8> {
        recs.join("\0").into_bytes()
    }

    #[test]
    fn parses_root() {
        let out = z(&["## main...origin/main [ahead 2, behind 1]", " M src/main.rs", "?? notes.txt", "!! target/", "A  docs/new.md", "R  b.txt", "a.txt", "?? newdir/", "UU both.txt", "!! src/gen.log", ""]);
        let s = parse(&out, "", "C:\\r");
        assert_eq!((s.branch.as_str(), s.ahead, s.behind), ("main", 2, 1));
        assert_eq!(s.items["src"], "M");
        assert_eq!(s.items["notes.txt"], "U");
        assert_eq!(s.items["target"], "I");
        assert_eq!(s.items["docs"], "A");
        assert_eq!(s.items["b.txt"], "M");
        assert!(!s.items.contains_key("a.txt"), "old name of a rename");
        assert_eq!(s.items["newdir"], "U");
        assert_eq!(s.items["both.txt"], "C");
        assert_eq!(s.changes, 6);
    }

    #[test]
    fn parses_subfolder_and_untracked_parent() {
        let out = z(&["## No commits yet on dev", " M Src/Main.rs", "!! src/gen.log", "?? other/x.txt", ""]);
        let s = parse(&out, "src", "C:\\r");
        assert_eq!(s.branch, "dev");
        assert_eq!(s.items["main.rs"], "M");
        assert_eq!(s.items["gen.log"], "I");
        assert_eq!(s.items.len(), 2);
        let out = z(&["## HEAD (no branch)", "?? newdir/", ""]);
        let s = parse(&out, "newdir/deep", "C:\\r");
        assert!(s.detached);
        assert_eq!(s.all, "U");
    }

    #[test]
    fn real_repository() {
        if git(Path::new("."), &["--version"]).is_none() {
            return; // no Git on this machine
        }
        let d = std::env::temp_dir().join(format!("files-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        git(&d, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(d.join("a.txt"), "1").unwrap();
        std::fs::write(d.join(".gitignore"), "*.log\n").unwrap();
        git(&d, &["add", "."]).unwrap();
        git(&d, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "x"]).unwrap();
        std::fs::write(d.join("a.txt"), "2").unwrap();
        std::fs::write(d.join("b.txt"), "new").unwrap();
        std::fs::write(d.join("x.log"), "").unwrap();
        std::fs::write(d.join("sub").join("c.txt"), "").unwrap();
        let s = status(&d.to_string_lossy()).unwrap();
        assert_eq!(s.branch, "main");
        assert_eq!(s.items.get("a.txt").map(String::as_str), Some("M"));
        assert_eq!(s.items.get("b.txt").map(String::as_str), Some("U"));
        assert_eq!(s.items.get("x.log").map(String::as_str), Some("I"));
        assert_eq!(s.items.get("sub").map(String::as_str), Some("U"));
        let s2 = status(&d.join("sub").to_string_lossy()).unwrap();
        assert_eq!(s2.all, "U");
        assert!(status(&std::env::temp_dir().to_string_lossy()).is_none() || find_root(&std::env::temp_dir()).is_some());
        let _ = std::fs::remove_dir_all(&d);
    }
}
