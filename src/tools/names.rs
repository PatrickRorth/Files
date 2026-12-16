//! Search by name: walks a folder with a few threads and hands over what it finds along the way. Can be stopped.

use super::jobs::cancelled;
use crate::Entry;
use serde::Serialize;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Folders that are listed but not searched: big, and rarely what someone looks for.
const SKIP: [&str; 5] = ["node_modules", ".git", "$recycle.bin", "system volume information", "winsxs"];
const THREADS: usize = 4;

pub struct Options<'a> {
    pub root: &'a str,
    /// Every word has to be in the name; upper and lower case are the same.
    pub query: &'a str,
    pub show_hidden: bool,
    pub max: usize,
    /// Gives up after this long; None = searches everything.
    pub time: Option<Duration>,
}

#[derive(Serialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub scanned: u64,
    pub matched: u64,
    pub cancelled: bool,
    /// Stopped at the result limit.
    pub limited: bool,
    pub ms: u64,
}

/// Folders still to search, and how many threads are in one (and may add more).
struct Todo {
    folders: VecDeque<PathBuf>,
    working: usize,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `progress(looked at, folder)` and `hits(found)` are called about eight times a second; the first hits at once.
pub fn search(o: &Options, flag: &AtomicBool, progress: &mut dyn FnMut(u64, &str), hits: &mut dyn FnMut(Vec<Entry>)) -> Summary {
    let start = Instant::now();
    let terms: Vec<String> = o.query.to_lowercase().split_whitespace().map(String::from).collect();
    if terms.is_empty() {
        return Summary::default();
    }
    let todo = Mutex::new(Todo { folders: VecDeque::from([PathBuf::from(o.root)]), working: 0 });
    let more = Condvar::new();
    let (scanned, matched) = (AtomicU64::new(0), AtomicU64::new(0));
    let stop = || cancelled(flag) || matched.load(Ordering::Relaxed) >= o.max as u64 || o.time.is_some_and(|t| start.elapsed() > t);
    let now_in = Mutex::new(String::new());
    let (tx, rx) = mpsc::channel::<Entry>();
    std::thread::scope(|sc| {
        for _ in 0..THREADS {
            let tx = tx.clone();
            let (todo, more, scanned, matched, stop, now_in, terms) = (&todo, &more, &scanned, &matched, &stop, &now_in, &terms);
            sc.spawn(move || loop {
                let dir = {
                    let mut t = locked(todo);
                    loop {
                        if stop() {
                            t.folders.clear();
                        }
                        if let Some(d) = t.folders.pop_front() {
                            t.working += 1;
                            break d;
                        }
                        if t.working == 0 {
                            more.notify_all();
                            return;
                        }
                        t = more.wait_timeout(t, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                };
                *locked(now_in) = dir.to_string_lossy().into_owned();
                let inside = look(&dir, o.show_hidden, terms, stop, scanned, &mut |e| {
                    if matched.fetch_add(1, Ordering::Relaxed) < o.max as u64 {
                        let _ = tx.send(e);
                    }
                });
                let mut t = locked(todo);
                t.folders.extend(inside);
                t.working -= 1;
                more.notify_all();
            });
        }
        drop(tx);
        let mut batch = Vec::new();
        let (mut sent, mut told) = (None::<Instant>, Instant::now());
        loop {
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(e) => batch.push(e),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if !batch.is_empty() && sent.is_none_or(|t| t.elapsed() >= Duration::from_millis(120)) {
                sent = Some(Instant::now());
                hits(std::mem::take(&mut batch));
            }
            if told.elapsed() >= Duration::from_millis(120) {
                told = Instant::now();
                let f = locked(&now_in).clone();
                progress(scanned.load(Ordering::Relaxed), &f);
            }
        }
        if !batch.is_empty() {
            hits(batch);
        }
    });
    let matched = matched.load(Ordering::Relaxed);
    Summary {
        scanned: scanned.load(Ordering::Relaxed),
        matched: matched.min(o.max as u64),
        cancelled: cancelled(flag),
        limited: matched >= o.max as u64,
        ms: start.elapsed().as_millis() as u64,
    }
}

/// Reports the matches in one folder and returns the folders in it.
fn look(dir: &Path, show_hidden: bool, terms: &[String], stop: &dyn Fn() -> bool, scanned: &AtomicU64, found: &mut dyn FnMut(Entry)) -> Vec<PathBuf> {
    let mut inside = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return inside };
    for (i, e) in rd.flatten().enumerate() {
        if i % 256 == 0 && stop() {
            break;
        }
        scanned.fetch_add(1, Ordering::Relaxed);
        let name = e.file_name().to_string_lossy().to_lowercase();
        let Ok(ft) = e.file_type() else { continue };
        // Windows hands these out along with the name; nothing is opened.
        let md = e.metadata().ok();
        let hidden = md.as_ref().is_some_and(|m| crate::attrs(m) & 0x6 != 0) || (!cfg!(windows) && name.starts_with('.'));
        if hidden && !show_hidden {
            continue;
        }
        if terms.iter().all(|t| name.contains(t.as_str())) {
            if let Some(m) = md {
                found(crate::entry_of(&e.path(), m));
            }
        }
        if ft.is_dir() && !ft.is_symlink() && !SKIP.contains(&name.as_str()) {
            inside.push(e.path());
        }
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_everything_streams_and_stops() {
        let d = std::env::temp_dir().join(format!("files-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for i in 0..40 {
            let sub = d.join(format!("s{}", i % 5)).join(format!("deep {i}"));
            std::fs::create_dir_all(&sub).unwrap();
            for n in 0..25 {
                std::fs::write(sub.join(format!("Årsrapport {i}-{n}.txt")), "x").unwrap();
            }
        }
        std::fs::create_dir_all(d.join("node_modules")).unwrap();
        std::fs::write(d.join("node_modules").join("årsrapport skip.txt"), "x").unwrap();
        let root = d.to_string_lossy().into_owned();
        let o = |query, max| Options { root: &root, query, show_hidden: false, max, time: None };
        let go = |o: &Options, flag: &AtomicBool| {
            let mut got = Vec::new();
            let s = search(o, flag, &mut |_, _| {}, &mut |b| got.extend(b));
            (s, got)
        };
        let on = AtomicBool::new(false);
        // Every word, any case, each file once, and what it says matches the file.
        let (s, got) = go(&o("ÅRS txt", 5000), &on);
        assert_eq!((s.matched, got.len(), s.cancelled, s.limited), (1000, 1000, false, false));
        assert_eq!(got.iter().map(|e| &e.path).collect::<std::collections::HashSet<_>>().len(), 1000);
        assert!(got.iter().all(|e| e.size == 1 && !e.dir && Path::new(&e.path).exists()));
        assert_eq!(s.scanned, 5 + 1 + 40 + 1000);
        assert_eq!(go(&o("deep 39", 5000), &on).1.len(), 1);
        assert_eq!(go(&o("node_modules", 5000), &on).1.len(), 1);
        assert_eq!(go(&o("  ", 5000), &on).0.scanned, 0);
        let (s, got) = go(&o("årsrapport", 60), &on);
        assert!(s.limited && got.len() == 60 && s.matched == 60);
        // Stopping: at once when asked before, and from the first hits on the way.
        let (s, got) = go(&o("årsrapport", 5000), &AtomicBool::new(true));
        assert!(s.cancelled && got.is_empty());
        let flag = AtomicBool::new(false);
        let mut batches = 0;
        let s = search(&o("årsrapport", 5000), &flag, &mut |_, _| {}, &mut |_| {
            batches += 1;
            flag.store(true, Ordering::Relaxed);
        });
        assert!(s.cancelled && batches >= 1);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
