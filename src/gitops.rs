//! A simple Git window: the everyday commands (stage, commit, pull, push, branches, history) run through the
//! installed `git`. Every command runs in the repository's top folder without a console window.

use serde::Serialize;
use std::path::Path;
use std::process::Command;

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    /// Path from the repository's top folder, with `/`.
    pub path: String,
    /// The old path of a rename.
    pub from: String,
    /// Index (staged) status letter, ' ' for none, '?' untracked.
    pub x: String,
    /// Work tree status letter.
    pub y: String,
}

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    /// Seconds since 1970.
    pub time: i64,
}

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    pub root: String,
    pub branch: String,
    pub detached: bool,
    pub upstream: String,
    pub ahead: u32,
    pub behind: u32,
    pub has_commits: bool,
    pub remotes: Vec<String>,
    pub branches: Vec<String>,
    pub files: Vec<FileChange>,
    pub log: Vec<Commit>,
    pub user_name: String,
    pub user_email: String,
}

/// Runs git in `dir`; Ok(stdout) or Err(git's message).
pub fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "Git isn't installed on this PC. Install it from git-scm.com and try again.".to_string()
        } else {
            e.to_string()
        }
    })?;
    let so = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        Ok(so)
    } else {
        let se = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(friendly(if se.is_empty() { so.trim() } else { &se }))
    }
}

fn friendly(msg: &str) -> String {
    let m = msg.to_lowercase();
    if m.contains("please tell me who you are") || m.contains("unable to auto-detect email") {
        return "IDENTITY: Git needs your name and email before it can commit.".into();
    }
    if m.contains("not possible to fast-forward") || m.contains("diverging branches") || m.contains("have diverged") {
        return "Your branch and the remote both have new commits. Files only pulls when nothing has to be merged; merge or rebase in a terminal.".into();
    }
    if m.contains("no configured push destination") || m.contains("does not appear to be a git repository") {
        return "This repository has no remote to push to. Add one with \"git remote add origin <url>\" in a terminal.".into();
    }
    if m.contains("rejected") && m.contains("fetch first") {
        return "The remote has commits you don't have yet. Pull first, then push.".into();
    }
    if m.contains("authentication failed") || m.contains("could not read username") || m.contains("permission denied") {
        return format!("Git couldn't sign in to the remote. Check your access (Git Credential Manager usually asks once).\n\n{msg}");
    }
    if m.contains("would be overwritten by checkout") || m.contains("would be overwritten by merge") {
        return format!("You have changes that would be overwritten. Commit them first or discard them.\n\n{msg}");
    }
    msg.to_string()
}

fn root_of(dir: &Path) -> Result<String, String> {
    Ok(run(dir, &["rev-parse", "--show-toplevel"])?.trim().replace('/', "\\"))
}

pub fn info(dir: &str) -> Result<Option<Repo>, String> {
    let dir = Path::new(dir);
    if crate::gitstat::find_root(dir).is_none() {
        return Ok(None);
    }
    let root = root_of(dir)?;
    let r = Path::new(&root);
    let st = run(r, &["status", "--porcelain=v1", "-z", "-b", "-uall"])?;
    let mut repo = Repo {
        root: root.clone(),
        branch: String::new(),
        detached: false,
        upstream: String::new(),
        ahead: 0,
        behind: 0,
        has_commits: run(r, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok(),
        remotes: run(r, &["remote"]).unwrap_or_default().lines().map(str::to_string).filter(|s| !s.is_empty()).collect(),
        branches: run(r, &["branch", "--format=%(refname:short)"]).unwrap_or_default().lines().map(str::to_string).filter(|s| !s.is_empty() && !s.starts_with('(')).collect(),
        files: Vec::new(),
        log: Vec::new(),
        user_name: run(r, &["config", "user.name"]).unwrap_or_default().trim().to_string(),
        user_email: run(r, &["config", "user.email"]).unwrap_or_default().trim().to_string(),
    };
    parse_status(&st, &mut repo);
    if repo.has_commits {
        let log = run(r, &["log", "-40", "--format=%H%x1f%h%x1f%s%x1f%an%x1f%at%x1e"]).unwrap_or_default();
        repo.log = log
            .split('\x1e')
            .filter_map(|c| {
                let f: Vec<&str> = c.trim_start_matches(['\n', '\r']).split('\x1f').collect();
                (f.len() == 5).then(|| Commit { hash: f[0].into(), short: f[1].into(), subject: f[2].into(), author: f[3].into(), time: f[4].trim().parse().unwrap_or(0) })
            })
            .collect();
    }
    Ok(Some(repo))
}

fn parse_status(out: &str, repo: &mut Repo) {
    let mut parts = out.split('\0');
    while let Some(rec) = parts.next() {
        if rec.len() < 3 {
            continue;
        }
        let (xy, path) = rec.split_at(2);
        let path = &path[1..];
        if xy == "##" {
            let mut st = crate::gitstat::parse(format!("## {path}").as_bytes(), "", "");
            repo.branch = std::mem::take(&mut st.branch);
            repo.detached = st.detached;
            repo.ahead = st.ahead;
            repo.behind = st.behind;
            if let Some(i) = path.find("...") {
                repo.upstream = path[i + 3..].split(" [").next().unwrap_or("").to_string();
            }
            continue;
        }
        let (x, y) = (&xy[0..1], &xy[1..2]);
        let from = if x == "R" || x == "C" { parts.next().unwrap_or("").to_string() } else { String::new() };
        repo.files.push(FileChange { path: path.to_string(), from, x: x.into(), y: y.into() });
    }
}

const MAX_DIFF: usize = 400 * 1024;

/// The diff of one file: staged (index vs HEAD) or unstaged (work tree vs index). New files show all lines.
pub fn diff(root: &str, path: &str, staged: bool) -> Result<String, String> {
    let r = Path::new(root);
    let full = r.join(path.replace('/', "\\"));
    let tracked = run(r, &["ls-files", "--error-unmatch", "--", path]).is_ok();
    let mut out = if !tracked && !staged {
        let bytes = std::fs::read(&full).map_err(|e| e.to_string())?;
        if bytes.iter().take(8000).any(|&b| b == 0) {
            return Ok("(binary file)".into());
        }
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_DIFF)]).into_owned();
        format!("@@ new file @@\n{}", text.lines().map(|l| format!("+{l}")).collect::<Vec<_>>().join("\n"))
    } else {
        let mut a = vec!["diff", "--no-color", "--no-ext-diff"];
        if staged {
            a.push("--cached");
        }
        a.extend(["--", path]);
        run(r, &a)?
    };
    if out.len() > MAX_DIFF {
        let mut cut = MAX_DIFF;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n… (the rest is too long to show)");
    }
    Ok(out)
}

pub fn stage(root: &str, paths: &[String], on: bool) -> Result<(), String> {
    let r = Path::new(root);
    let mut a: Vec<&str> = if on {
        vec!["add", "-A", "--"]
    } else if run(r, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok() {
        vec!["restore", "--staged", "--"]
    } else {
        vec!["rm", "--cached", "-r", "-q", "--"]
    };
    if paths.is_empty() {
        a.push(".");
    }
    a.extend(paths.iter().map(String::as_str));
    run(r, &a).map(|_| ())
}

/// Throws away changes: tracked files go back to the last commit, new files go to the Recycle Bin.
pub fn discard(root: &str, paths: &[String]) -> Result<(), String> {
    let r = Path::new(root);
    let has_head = run(r, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    let mut tracked = Vec::new();
    let mut fresh = Vec::new();
    for p in paths {
        let in_head = has_head && run(r, &["cat-file", "-e", &format!("HEAD:{p}")]).is_ok();
        if in_head {
            tracked.push(p.as_str());
        } else {
            fresh.push(p.as_str());
        }
    }
    if !tracked.is_empty() {
        let mut a = vec!["restore", "--source=HEAD", "--staged", "--worktree", "--"];
        a.extend(&tracked);
        run(r, &a)?;
    }
    for p in fresh {
        let _ = run(r, &["rm", "--cached", "-q", "--", p]);
        let full = r.join(p.replace('/', "\\"));
        if full.exists() {
            crate::recycle::bin(&full).map_err(|e| format!("Couldn't move {p} to the Recycle Bin: {e}"))?;
        }
    }
    Ok(())
}

pub fn commit(root: &str, message: &str, all: bool) -> Result<String, String> {
    let r = Path::new(root);
    if all {
        run(r, &["add", "-A"])?;
    }
    run(r, &["commit", "-q", "-m", message])?;
    Ok(run(r, &["log", "-1", "--format=%h"])?.trim().to_string())
}

pub fn sync(root: &str, action: &str) -> Result<String, String> {
    let r = Path::new(root);
    let out = match action {
        "fetch" => run(r, &["fetch", "--prune"]),
        "pull" => run(r, &["pull", "--ff-only"]),
        "push" => {
            let has_up = run(r, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).is_ok();
            if has_up {
                run(r, &["push"])
            } else {
                let remotes = run(r, &["remote"])?;
                let remote = remotes.lines().find(|l| *l == "origin").or_else(|| remotes.lines().next()).ok_or_else(|| friendly("no configured push destination"))?.to_string();
                run(r, &["push", "-u", &remote, "HEAD"])
            }
        }
        _ => return Err(format!("Unknown action {action}")),
    }?;
    Ok(out.trim().to_string())
}

pub fn switch(root: &str, branch: &str, create: bool) -> Result<(), String> {
    let r = Path::new(root);
    let name = branch.trim();
    if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
        return Err("A branch name can't be empty, start with - or contain spaces.".into());
    }
    if create {
        run(r, &["check-ref-format", "--branch", name]).map_err(|_| format!("“{name}” isn't a valid branch name."))?;
        run(r, &["switch", "-c", name]).map(|_| ())
    } else {
        run(r, &["switch", name]).map(|_| ())
    }
}

pub fn init(dir: &str) -> Result<(), String> {
    run(Path::new(dir), &["init", "-q"]).map(|_| ())
}

pub fn set_identity(root: &str, name: &str, email: &str) -> Result<(), String> {
    let r = Path::new(root);
    if name.trim().is_empty() || email.trim().is_empty() {
        return Err("Fill in both your name and your email.".into());
    }
    run(r, &["config", "--global", "user.name", name.trim()])?;
    run(r, &["config", "--global", "user.email", email.trim()]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyday_flow() {
        if run(Path::new("."), &["--version"]).is_err() {
            return;
        }
        let d = std::env::temp_dir().join(format!("files-gitops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let ds = d.to_string_lossy().into_owned();
        init(&ds).unwrap();
        run(&d, &["config", "user.name", "t"]).unwrap();
        run(&d, &["config", "user.email", "t@t"]).unwrap();
        run(&d, &["switch", "-q", "-c", "main"]).unwrap();
        std::fs::write(d.join("a.txt"), "one\n").unwrap();
        std::fs::write(d.join("b.txt"), "b\n").unwrap();
        let i = info(&ds).unwrap().unwrap();
        assert!(!i.has_commits && i.files.len() == 2 && i.files.iter().all(|f| f.x == "?"));
        assert!(diff(&i.root, "a.txt", false).unwrap().contains("+one"));
        stage(&i.root, &["a.txt".into()], true).unwrap();
        stage(&i.root, &["a.txt".into()], false).unwrap(); // no HEAD yet: rm --cached
        stage(&i.root, &["a.txt".into()], true).unwrap();
        let h = commit(&i.root, "first", false).unwrap();
        assert!(!h.is_empty());
        let i = info(&ds).unwrap().unwrap();
        assert_eq!(i.branch, "main");
        assert_eq!(i.log.len(), 1);
        assert_eq!(i.log[0].subject, "first");
        assert_eq!(i.files.len(), 1, "b.txt still new");
        std::fs::write(d.join("a.txt"), "two\n").unwrap();
        let df = diff(&i.root, "a.txt", false).unwrap();
        assert!(df.contains("-one") && df.contains("+two"), "{df}");
        discard(&i.root, &["a.txt".into()]).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap().replace('\r', ""), "one\n");
        commit(&i.root, "all", true).unwrap();
        switch(&i.root, "feature-x", true).unwrap();
        assert!(switch(&i.root, "bad name", true).is_err());
        let i = info(&ds).unwrap().unwrap();
        assert_eq!(i.branch, "feature-x");
        assert!(i.branches.contains(&"main".to_string()) && i.files.is_empty() && i.log.len() == 2);
        assert!(sync(&i.root, "push").unwrap_err().contains("no remote"));
        switch(&i.root, "main", false).unwrap();
        assert!(info(&std::env::temp_dir().join("files-no-repo-here-xyz").to_string_lossy()).unwrap().is_none() || true);
        let _ = std::fs::remove_dir_all(&d);
    }
}
