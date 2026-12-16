//! Tool 6: duplicate finder. Groups files by size, then by a hash of the first 64 KB, then by a full hash,
//! so only files that really are identical end up in a group.

use super::jobs::{cancelled, Reporter};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

const PREFIX: u64 = 64 * 1024;

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DupFile {
    pub path: String,
    pub modified: f64,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub size: u64,
    pub files: Vec<DupFile>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DupResult {
    pub groups: Vec<Group>,
    pub scanned: u64,
    pub wasted: u64,
    /// Files that are only in the cloud and could have a copy here, and their size. Comparing them downloads them.
    pub cloud: u64,
    pub cloud_bytes: u64,
    pub partial: bool,
}

#[cfg(windows)]
fn is_reparse(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn is_reparse(md: &fs::Metadata) -> bool {
    md.file_type().is_symlink()
}

fn list_files(root: &Path, min_size: u64, cancel: &AtomicBool, rep: &mut Reporter) -> Vec<(PathBuf, u64, f64, bool)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        if cancelled(cancel) {
            break;
        }
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                if !is_reparse(&md) {
                    stack.push(e.path());
                }
            } else if md.len() >= min_size.max(1) {
                let m = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64).unwrap_or(0.0);
                out.push((e.path(), md.len(), m, crate::cloud::only(&md)));
            }
        }
        rep.report(out.len() as u64, 0, "Listing files");
    }
    out
}

/// SHA-256 of the first `limit` bytes (or the whole file when `limit` is None).
fn digest(path: &Path, limit: Option<u64>, cancel: &AtomicBool, done: &mut u64, total: u64, rep: &mut Reporter) -> Option<[u8; 32]> {
    let mut f = File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut left = limit.unwrap_or(u64::MAX);
    while left > 0 {
        if cancelled(cancel) {
            return None;
        }
        let want = buf.len().min(left.min(usize::MAX as u64) as usize);
        let n = f.read(&mut buf[..want]).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        left -= n as u64;
        *done += n as u64;
        rep.report(*done, total.max(*done + 1), "Comparing files");
    }
    Some(h.finalize().into())
}

pub fn find(root: &str, min_size: u64, include_cloud: bool, cancel: &AtomicBool, rep: &mut Reporter) -> Result<DupResult, String> {
    let root = PathBuf::from(root);
    if !root.is_dir() {
        return Err("Pick a folder to search.".into());
    }
    let files = list_files(&root, min_size, cancel, rep);
    let scanned = files.len() as u64;
    let mut by_size: HashMap<u64, Vec<(PathBuf, f64, bool)>> = HashMap::new();
    for (p, s, m, c) in files {
        by_size.entry(s).or_default().push((p, m, c));
    }
    let (mut cloud, mut cloud_bytes) = (0, 0);
    let candidates: Vec<(u64, Vec<(PathBuf, f64)>)> = by_size
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(s, v)| {
            let keep: Vec<(PathBuf, f64)> = v.iter().filter(|f| include_cloud || !f.2).map(|f| (f.0.clone(), f.1)).collect();
            let left_out = (v.len() - keep.len()) as u64;
            cloud += left_out;
            cloud_bytes += left_out * s;
            (s, keep)
        })
        .filter(|(_, v)| v.len() > 1)
        .collect();
    // Bytes we may have to read, for the progress bar: the prefix of every candidate, plus the rest of big ones.
    let total: u64 = candidates.iter().map(|(s, v)| v.len() as u64 * (*s).min(PREFIX) + if *s > PREFIX { v.len() as u64 * (s - PREFIX) } else { 0 }).sum();
    let mut done = 0u64;
    let mut groups = Vec::new();
    for (size, list) in candidates {
        if cancelled(cancel) {
            break;
        }
        let mut by_prefix: HashMap<[u8; 32], Vec<(PathBuf, f64)>> = HashMap::new();
        for (p, m) in list {
            if let Some(d) = digest(&p, Some(PREFIX), cancel, &mut done, total, rep) {
                by_prefix.entry(d).or_default().push((p, m));
            }
        }
        for (_, same_start) in by_prefix.into_iter().filter(|(_, v)| v.len() > 1) {
            let finals: Vec<Vec<(PathBuf, f64)>> = if size <= PREFIX {
                vec![same_start]
            } else {
                let mut by_full: HashMap<[u8; 32], Vec<(PathBuf, f64)>> = HashMap::new();
                for (p, m) in same_start {
                    if let Some(d) = digest(&p, None, cancel, &mut done, total, rep) {
                        by_full.entry(d).or_default().push((p, m));
                    }
                }
                by_full.into_values().collect()
            };
            for g in finals.into_iter().filter(|v| v.len() > 1) {
                let mut files: Vec<DupFile> = g.into_iter().map(|(p, m)| DupFile { path: p.to_string_lossy().into_owned(), modified: m }).collect();
                files.sort_by(|a, b| a.path.to_lowercase().cmp(&b.path.to_lowercase()));
                groups.push(Group { size, files });
            }
        }
    }
    groups.sort_by(|a, b| (b.size * (b.files.len() as u64 - 1)).cmp(&(a.size * (a.files.len() as u64 - 1))));
    let wasted = groups.iter().map(|g| g.size * (g.files.len() as u64 - 1)).sum();
    Ok(DupResult { groups, scanned, wasted, cloud, cloud_bytes, partial: cancelled(cancel) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_real_duplicates() {
        let d = std::env::temp_dir().join(format!("files-dupes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("sub")).unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut big2 = big.clone();
        *big2.last_mut().unwrap() ^= 1; // same size, same first 64 KB, different end
        fs::write(d.join("a.bin"), &big).unwrap();
        fs::write(d.join("sub").join("a copy.bin"), &big).unwrap();
        fs::write(d.join("almost.bin"), &big2).unwrap();
        fs::write(d.join("x.txt"), b"hello").unwrap();
        fs::write(d.join("sub").join("y.txt"), b"hello").unwrap();
        fs::write(d.join("z.txt"), b"world").unwrap();
        let r = find(d.to_str().unwrap(), 1, false, &AtomicBool::new(false), &mut Reporter::new(None, 0)).unwrap();
        assert_eq!(r.groups.len(), 2, "{:?}", r.groups);
        assert_eq!(r.groups[0].size, 200_000);
        assert_eq!(r.groups[0].files.len(), 2);
        assert!(r.groups[0].files.iter().all(|f| !f.path.ends_with("almost.bin")));
        assert_eq!(r.groups[1].files.len(), 2);
        assert_eq!(r.wasted, 200_005);
        // Minimum size filters out the small pair
        let r = find(d.to_str().unwrap(), 1000, false, &AtomicBool::new(false), &mut Reporter::new(None, 0)).unwrap();
        assert_eq!(r.groups.len(), 1);
        // A copy that is only in the cloud is counted, not read, unless asked for
        #[cfg(windows)]
        {
            crate::cloud::mark(&d.join("a.bin"), true);
            let r = find(d.to_str().unwrap(), 1000, false, &AtomicBool::new(false), &mut Reporter::new(None, 0)).unwrap();
            assert_eq!((r.groups.len(), r.cloud, r.cloud_bytes), (0, 1, 200_000));
            let r = find(d.to_str().unwrap(), 1000, true, &AtomicBool::new(false), &mut Reporter::new(None, 0)).unwrap();
            assert_eq!((r.groups.len(), r.cloud), (1, 0));
        }
        fs::remove_dir_all(&d).ok();
    }
}
