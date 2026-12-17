//! Tool 7: folder compare. Lists what is only on one side, what differs, and what is the same, and copies
//! chosen differences across. A file that gets replaced goes to the Recycle Bin first.

use super::jobs::{cancelled, Reporter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug)]
struct Meta {
    dir: bool,
    size: u64,
    modified: f64,
    cloud: bool,
}

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Diff {
    /// Path relative to both roots, with `\` (or `/`) separators.
    pub rel: String,
    /// left, right, changed, same
    pub kind: String,
    /// For changed items: which side was modified later ("left", "right" or "").
    pub newer: String,
    pub dir: bool,
    pub lsize: u64,
    pub rsize: u64,
    pub lmod: f64,
    pub rmod: f64,
    /// Asked to compare the contents, but one side is only in the cloud: judged by size and date instead.
    pub by_date: bool,
}

fn meta(md: &fs::Metadata) -> Meta {
    Meta {
        dir: md.is_dir(),
        size: if md.is_dir() { 0 } else { md.len() },
        modified: md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64).unwrap_or(0.0),
        cloud: crate::cloud::only(md),
    }
}

/// One level of a folder, keyed by lower-case name (Windows names ignore case).
fn level(dir: &Path) -> BTreeMap<String, (String, Meta)> {
    let mut out = BTreeMap::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Ok(md) = e.metadata() {
                let name = e.file_name().to_string_lossy().into_owned();
                out.insert(name.to_lowercase(), (name, meta(&md)));
            }
        }
    }
    out
}

fn file_hash(p: &Path, cancel: &AtomicBool) -> Option<[u8; 32]> {
    let mut f = File::open(p).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancelled(cancel) {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finalize().into())
}

pub fn compare(left: &str, right: &str, recursive: bool, by_content: bool, cancel: &AtomicBool, rep: &mut Reporter) -> Result<Vec<Diff>, String> {
    let (l, r) = (PathBuf::from(left), PathBuf::from(right));
    if !l.is_dir() || !r.is_dir() {
        return Err("Both sides need to be folders that exist.".into());
    }
    if crate::same_path(&l, &r) {
        return Err("Pick two different folders.".into());
    }
    let mut out = Vec::new();
    let mut stack: Vec<String> = vec![String::new()];
    let mut seen = 0u64;
    while let Some(rel) = stack.pop() {
        if cancelled(cancel) {
            break;
        }
        let (ld, rd) = (l.join(&rel), r.join(&rel));
        let (la, ra) = (level(&ld), level(&rd));
        let join = |name: &str| if rel.is_empty() { name.to_string() } else { format!("{rel}{}{name}", std::path::MAIN_SEPARATOR) };
        let mut keys: Vec<&String> = la.keys().chain(ra.keys()).collect();
        keys.sort();
        keys.dedup();
        for k in keys {
            seen += 1;
            rep.report(seen, 0, &rel);
            match (la.get(k), ra.get(k)) {
                (Some((n, m)), None) => out.push(Diff { rel: join(n), kind: "left".into(), newer: String::new(), dir: m.dir, lsize: m.size, rsize: 0, lmod: m.modified, rmod: 0.0, by_date: false }),
                (None, Some((n, m))) => out.push(Diff { rel: join(n), kind: "right".into(), newer: String::new(), dir: m.dir, lsize: 0, rsize: m.size, lmod: 0.0, rmod: m.modified, by_date: false }),
                (Some((n, a)), Some((_, b))) => {
                    if a.dir && b.dir {
                        if recursive {
                            stack.push(join(n));
                        }
                        continue;
                    }
                    if a.dir != b.dir {
                        // A file on one side and a folder on the other: show it as changed, don't copy over it blindly.
                        out.push(Diff { rel: join(n), kind: "changed".into(), newer: String::new(), dir: false, lsize: a.size, rsize: b.size, lmod: a.modified, rmod: b.modified, by_date: false });
                        continue;
                    }
                    // Timestamps within 2 s count as equal (FAT and some network drives round them).
                    let times_equal = (a.modified - b.modified).abs() <= 2000.0;
                    let by_date = by_content && a.size == b.size && (a.cloud || b.cloud);
                    let same = if a.size != b.size {
                        false
                    } else if by_content && !by_date {
                        let p = join(n);
                        match (file_hash(&l.join(&p), cancel), file_hash(&r.join(&p), cancel)) {
                            (Some(x), Some(y)) => x == y,
                            _ => false,
                        }
                    } else {
                        times_equal
                    };
                    let newer = if same || times_equal { "" } else if a.modified > b.modified { "left" } else { "right" };
                    out.push(Diff {
                        rel: join(n),
                        kind: if same { "same" } else { "changed" }.into(),
                        newer: newer.into(),
                        dir: false,
                        lsize: a.size,
                        rsize: b.size,
                        lmod: a.modified,
                        rmod: b.modified,
                        by_date,
                    });
                }
                (None, None) => {}
            }
        }
    }
    out.sort_by(|a, b| a.rel.to_lowercase().cmp(&b.rel.to_lowercase()));
    Ok(out)
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CopyStep {
    pub from: String,
    pub to: String,
}

/// Moves a file that is about to be replaced to the Recycle Bin (tests delete it, to keep the bin clean). Drives without
/// a Recycle Bin: it is deleted, as the window says.
#[cfg(not(test))]
fn discard(p: &Path) -> Result<(), String> {
    if !crate::recycle::has_bin(p) {
        return fs::remove_file(p).map_err(crate::friendly);
    }
    crate::recycle::bin(p).map_err(|e| format!("Couldn't move the old “{}” to the Recycle Bin: {e}", p.display()))
}
#[cfg(test)]
fn discard(p: &Path) -> Result<(), String> {
    fs::remove_file(p).map_err(crate::friendly)
}

/// Copies each `from` to the exact path `to`. An existing file at `to` goes to the Recycle Bin first.
pub fn copy_steps(steps: &[CopyStep]) -> Result<usize, String> {
    let mut done = 0;
    for s in steps {
        let (src, dst) = (Path::new(&s.from), Path::new(&s.to));
        if !src.exists() {
            return Err(format!("“{}” is no longer there. Compare again.", src.display()));
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(crate::friendly)?;
        }
        if dst.exists() {
            if dst.is_dir() != src.is_dir() {
                return Err(format!("“{}” is a file on one side and a folder on the other. Sort that out by hand.", dst.display()));
            }
            if dst.is_dir() {
                return Err(format!("The folder “{}” already exists. Compare again to see what differs inside it.", dst.display()));
            }
            discard(dst)?;
        }
        crate::copy_rec(src, dst).map_err(crate::friendly)?;
        done += 1;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_each_kind() {
        let base = std::env::temp_dir().join(format!("files-cmp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (l, r) = (base.join("L"), base.join("R"));
        for d in [&l, &r] {
            fs::create_dir_all(d.join("sub")).unwrap();
        }
        fs::write(l.join("only-left.txt"), "x").unwrap();
        fs::write(r.join("only-right.txt"), "y").unwrap();
        fs::create_dir_all(l.join("left-dir")).unwrap();
        fs::write(l.join("same.txt"), "same").unwrap();
        fs::copy(l.join("same.txt"), r.join("same.txt")).unwrap(); // copy keeps the timestamp
        fs::write(l.join("sub").join("diff.txt"), "aaaa").unwrap();
        fs::write(r.join("sub").join("diff.txt"), "bbbbbb").unwrap();
        let none = AtomicBool::new(false);
        let d = compare(l.to_str().unwrap(), r.to_str().unwrap(), true, true, &none, &mut Reporter::new(None, 0)).unwrap();
        let kind = |rel: &str| d.iter().find(|x| x.rel == rel).map(|x| x.kind.clone()).unwrap_or_default();
        assert_eq!(kind("only-left.txt"), "left");
        assert_eq!(kind("only-right.txt"), "right");
        assert_eq!(kind("left-dir"), "left");
        assert_eq!(kind("same.txt"), "same");
        let sub = format!("sub{}diff.txt", std::path::MAIN_SEPARATOR);
        assert_eq!(kind(&sub), "changed");
        // Copy the differences left → right, then everything left-side is equal
        let steps: Vec<CopyStep> = d
            .iter()
            .filter(|x| x.kind == "left" || x.kind == "changed")
            .map(|x| CopyStep { from: l.join(&x.rel).to_string_lossy().into_owned(), to: r.join(&x.rel).to_string_lossy().into_owned() })
            .collect();
        copy_steps(&steps).unwrap();
        let d2 = compare(l.to_str().unwrap(), r.to_str().unwrap(), true, true, &none, &mut Reporter::new(None, 0)).unwrap();
        assert!(d2.iter().all(|x| x.kind == "same" || x.kind == "right"), "{d2:?}");
        assert!(compare(l.to_str().unwrap(), l.to_str().unwrap(), true, false, &none, &mut Reporter::new(None, 0)).is_err());
        fs::remove_dir_all(&base).ok();
    }
}
