//! Tool 2: folder size map. Scans a folder tree once, keeps folder totals in memory and hands the window
//! one level at a time, plus the largest files found anywhere.

use super::jobs::{cancelled, Reporter};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

const TOP_FILES: usize = 500;

#[derive(Default, Debug)]
struct Dir {
    name: String,
    size: u64,
    files: u64,
    dirs: u64,
    modified: f64,
    children: Vec<Dir>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub struct TopFile {
    pub size: u64,
    pub path: String,
    pub name: String,
    pub modified: u64,
}

pub struct Scan {
    root: PathBuf,
    tree: Dir,
    top: Vec<TopFile>,
    errors: u64,
    partial: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub root: String,
    pub size: u64,
    pub files: u64,
    pub dirs: u64,
    pub errors: u64,
    pub partial: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub files: u64,
    pub modified: f64,
}

#[derive(Default, Clone)]
pub struct Scans(Arc<Mutex<HashMap<u64, Arc<Mutex<Scan>>>>>);

impl Scans {
    pub fn put(&self, id: u64, scan: Scan) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Arc::new(Mutex::new(scan)));
    }
    pub fn get(&self, id: u64) -> Result<Arc<Mutex<Scan>>, String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned().ok_or_else(|| "This scan is gone. Scan again.".to_string())
    }
    pub fn drop_scan(&self, id: u64) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }
}

fn millis(t: std::io::Result<std::time::SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64).unwrap_or(0.0)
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

struct Walk<'a> {
    cancel: &'a AtomicBool,
    rep: &'a mut Reporter,
    files: u64,
    errors: u64,
    top: BinaryHeap<Reverse<TopFile>>,
}

impl Walk<'_> {
    fn dir(&mut self, path: &Path, name: String) -> Dir {
        let mut d = Dir { name, ..Default::default() };
        if cancelled(self.cancel) {
            return d;
        }
        let rd = match fs::read_dir(path) {
            Ok(rd) => rd,
            Err(_) => {
                self.errors += 1;
                return d;
            }
        };
        for e in rd {
            let Ok(e) = e else {
                self.errors += 1;
                continue;
            };
            let Ok(md) = e.metadata() else {
                self.errors += 1;
                continue;
            };
            let child_name = e.file_name().to_string_lossy().into_owned();
            let m = millis(md.modified());
            if md.is_dir() {
                // Junctions and directory links point elsewhere; counting them would count data twice.
                if is_reparse(&md) {
                    continue;
                }
                let c = self.dir(&e.path(), child_name);
                d.size += c.size;
                d.files += c.files;
                d.dirs += c.dirs + 1;
                d.modified = d.modified.max(c.modified);
                d.children.push(c);
            } else {
                let size = md.len();
                d.size += size;
                d.files += 1;
                d.modified = d.modified.max(m);
                self.files += 1;
                let tf = TopFile { size, path: e.path().to_string_lossy().into_owned(), name: child_name, modified: m as u64 };
                if self.top.len() < TOP_FILES {
                    self.top.push(Reverse(tf));
                } else if self.top.peek().map_or(false, |Reverse(min)| size > min.size) {
                    self.top.pop();
                    self.top.push(Reverse(tf));
                }
            }
        }
        d.children.sort_by(|a, b| b.size.cmp(&a.size));
        self.rep.report(self.files, 0, &path.to_string_lossy());
        d
    }
}

pub fn scan(path: &str, cancel: &AtomicBool, rep: &mut Reporter) -> Result<Scan, String> {
    let root = PathBuf::from(path);
    if !root.is_dir() {
        return Err("Pick a folder or a drive to scan.".into());
    }
    let mut w = Walk { cancel, rep, files: 0, errors: 0, top: BinaryHeap::new() };
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string());
    let tree = w.dir(&root, name);
    let partial = cancelled(cancel);
    let mut top: Vec<TopFile> = w.top.into_iter().map(|Reverse(t)| t).collect();
    top.sort_by(|a, b| b.size.cmp(&a.size));
    Ok(Scan { root, tree, top, errors: w.errors, partial })
}

impl Scan {
    pub fn summary(&self) -> Summary {
        Summary {
            root: self.root.to_string_lossy().into_owned(),
            size: self.tree.size,
            files: self.tree.files,
            dirs: self.tree.dirs,
            errors: self.errors,
            partial: self.partial,
        }
    }

    /// The chain of folder names from the scan root to `path` (empty for the root itself).
    fn rel(&self, path: &Path) -> Result<Vec<String>, String> {
        let p = path.strip_prefix(&self.root).map_err(|_| "That folder isn't part of this scan.".to_string())?;
        Ok(p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect())
    }

    fn node(&self, path: &Path) -> Result<&Dir, String> {
        let mut d = &self.tree;
        for part in self.rel(path)? {
            d = d.children.iter().find(|c| c.name.eq_ignore_ascii_case(&part)).ok_or("That folder isn't part of this scan.")?;
        }
        Ok(d)
    }

    /// Subfolders (from the scan) and files (read now) of one folder, biggest first.
    pub fn children(&self, path: &str) -> Result<Vec<Item>, String> {
        let p = PathBuf::from(path);
        let node = self.node(&p)?;
        let mut out: Vec<Item> = node
            .children
            .iter()
            .map(|c| Item { name: c.name.clone(), path: p.join(&c.name).to_string_lossy().into_owned(), dir: true, size: c.size, files: c.files, modified: c.modified })
            .collect();
        if let Ok(rd) = fs::read_dir(&p) {
            for e in rd.flatten() {
                let Ok(md) = e.metadata() else { continue };
                if md.is_dir() {
                    continue;
                }
                out.push(Item {
                    name: e.file_name().to_string_lossy().into_owned(),
                    path: e.path().to_string_lossy().into_owned(),
                    dir: false,
                    size: md.len(),
                    files: 1,
                    modified: millis(md.modified()),
                });
            }
        }
        out.sort_by(|a, b| b.size.cmp(&a.size));
        Ok(out)
    }

    pub fn top(&self) -> Vec<TopFile> {
        self.top.clone()
    }

    /// Takes a deleted file or folder out of the totals, so the map stays right without a rescan.
    pub fn forget(&mut self, path: &str, size: u64, files: u64, was_dir: bool) {
        let p = PathBuf::from(path);
        self.top.retain(|t| !(t.path.eq_ignore_ascii_case(path) || (was_dir && Path::new(&t.path).starts_with(&p))));
        let Ok(parts) = self.rel(&p) else { return };
        if parts.is_empty() {
            return;
        }
        let mut d = &mut self.tree;
        d.size = d.size.saturating_sub(size);
        d.files = d.files.saturating_sub(files);
        for (i, part) in parts.iter().enumerate() {
            let last = i == parts.len() - 1;
            if last {
                if was_dir {
                    if let Some(pos) = d.children.iter().position(|c| c.name.eq_ignore_ascii_case(part)) {
                        let gone = d.children.remove(pos);
                        d.dirs = d.dirs.saturating_sub(gone.dirs + 1);
                    }
                }
                break;
            }
            let Some(next) = d.children.iter_mut().find(|c| c.name.eq_ignore_ascii_case(part)) else { return };
            d = next;
            d.size = d.size.saturating_sub(size);
            d.files = d.files.saturating_sub(files);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_children_top_and_forget() {
        let root = std::env::temp_dir().join(format!("files-sizemap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a").join("deep")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("a").join("deep").join("big.bin"), vec![0u8; 5000]).unwrap();
        fs::write(root.join("a").join("small.txt"), vec![0u8; 100]).unwrap();
        fs::write(root.join("b").join("mid.bin"), vec![0u8; 2000]).unwrap();
        fs::write(root.join("top.txt"), vec![0u8; 10]).unwrap();
        let mut s = scan(root.to_str().unwrap(), &AtomicBool::new(false), &mut Reporter::new(None, 0)).unwrap();
        let sum = s.summary();
        assert_eq!(sum.size, 7110);
        assert_eq!(sum.files, 4);
        assert_eq!(sum.dirs, 3);
        let kids = s.children(root.to_str().unwrap()).unwrap();
        assert_eq!(kids.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), vec!["a", "b", "top.txt"]);
        assert_eq!(kids[0].size, 5100);
        assert_eq!(s.top()[0].name, "big.bin");
        let deep = root.join("a").join("deep");
        s.forget(deep.to_str().unwrap(), 5000, 1, true);
        assert_eq!(s.summary().size, 2110);
        assert_eq!(s.children(root.join("a").to_str().unwrap()).unwrap().iter().filter(|k| k.dir).count(), 0);
        assert!(s.top().iter().all(|t| t.name != "big.bin"));
        fs::remove_dir_all(&root).ok();
    }
}
