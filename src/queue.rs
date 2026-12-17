//! The copy queue: copy and move jobs run one after another, except that jobs on different disks run at the same time
//! (each on its own thread), with progress, speed, pause and
//! stop, and a question whenever a name already exists (replace, skip or keep both).

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

mod archive_jobs;
mod disks;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Choice {
    Replace,
    Skip,
    Keep,
}

/// A name that already exists in the destination, waiting for the person to choose.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub name: String,
    pub dest_dir: String,
    pub src_size: u64,
    pub src_modified: u64,
    pub dst_size: u64,
    pub dst_modified: u64,
    pub src_dir: bool,
    pub dst_dir: bool,
}

/// An item that couldn't be copied or moved because a program has a file open. Nothing of it was changed, so it can
/// be tried again once the program lets go.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Stuck {
    pub source: PathBuf,
    /// What is open: the source, or what it was going to replace.
    pub file: PathBuf,
    #[serde(skip)]
    target: PathBuf,
    /// The item of the job it belongs to (itself, or the folder it is in).
    #[serde(skip)]
    root: PathBuf,
    /// The person already chose to replace what is there.
    #[serde(skip)]
    replace: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: u64,
    pub copy: bool,
    /// "copy", "move", "extract" (archives into `dest`) or "compress" (`sources` into the ZIP file `dest`).
    pub kind: String,
    pub dest: String,
    pub sources: Vec<String>,
    /// queued, counting, running, paused, waiting (for a conflict answer), done, stopped
    pub status: String,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_files: u64,
    pub done_files: u64,
    pub skipped: u64,
    pub current: String,
    pub bytes_per_sec: u64,
    pub error_count: u64,
    pub errors: Vec<String>,
    /// Open in a program (counted in `error_count` too, but not in `errors`). The window gets the first 100.
    #[serde(serialize_with = "first_100")]
    pub stuck: Vec<Stuck>,
    pub stuck_count: u64,
    /// Windows refused access to these (source, where it was going). They can be done as administrator, on this PC's
    /// own drives. The window gets the first 100.
    #[serde(serialize_with = "first_100_pairs")]
    pub denied: Vec<(String, String)>,
    pub denied_count: u64,
    /// For trying again: exactly these items, instead of `sources`.
    #[serde(skip)]
    again: Vec<Stuck>,
    /// The new top-level items (for selecting them, and for undo).
    pub results: Vec<String>,
    /// For moves: where each top-level item came from, matching `results` (for undo).
    pub moved_from: Vec<String>,
    /// Matching `results`: the item went into a folder that was already there (undo leaves those alone).
    pub merged: Vec<bool>,
    /// Items that were replaced (they went to the Recycle Bin), so undo can bring them back.
    pub replaced: Vec<String>,
    pub conflict: Option<Conflict>,
    /// Read each copied file back and compare it with the original (moves remove the original only if it matches).
    pub verify: bool,
    /// Files that were read back and matched.
    pub verified: u64,
    /// Files whose copy didn't match the original (the copy was removed, the original kept).
    pub mismatched: u64,
    #[serde(skip)]
    pause: bool,
    #[serde(skip)]
    cancel: bool,
    #[serde(skip)]
    answer: Option<Choice>,
    #[serde(skip)]
    for_all: Option<Choice>,
    #[serde(skip)]
    sample: (Option<Instant>, u64),
    /// The disks it reads from and writes to (see `disks`).
    #[serde(skip)]
    disks: Vec<String>,
}

fn first_100_pairs<S: serde::Serializer>(v: &[(String, String)], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(v.iter().take(100))
}

fn first_100<S: serde::Serializer>(v: &[Stuck], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(v.iter().take(100))
}

fn is_locked(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32) | Some(33))
}

/// Whether a program keeps this file from being copied (read) or moved (deleted where it is).
fn busy(p: &Path, copy: bool) -> bool {
    let p = crate::forcedel::verbatim(p);
    if copy {
        matches!(std::fs::File::open(p), Err(e) if is_locked(&e))
    } else {
        crate::forcedel::held(&p)
    }
}

#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    next: u64,
}

#[derive(Default)]
pub struct Inner {
    state: Mutex<State>,
    cv: Condvar,
    last_emit: Mutex<Option<Instant>>,
    app: Mutex<Option<tauri::AppHandle>>,
}

#[derive(Clone, Default)]
pub struct Queue(pub Arc<Inner>);

fn modified_ms(m: &std::fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Queue {
    pub fn set_app(&self, app: tauri::AppHandle) {
        *self.0.app.lock().unwrap() = Some(app);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Everything the panel shows. Finished jobs stay until the window clears them.
    pub fn list(&self) -> Vec<Job> {
        self.lock().jobs.iter().cloned().collect()
    }

    /// Sends the list to the windows, at most five times a second unless `force`.
    fn emit(&self, force: bool) {
        {
            let mut last = self.0.last_emit.lock().unwrap();
            if !force && last.is_some_and(|t| t.elapsed() < Duration::from_millis(200)) {
                return;
            }
            *last = Some(Instant::now());
        }
        if let Some(app) = self.0.app.lock().unwrap().clone() {
            use tauri::Emitter;
            let _ = app.emit("queue", self.list());
        }
    }

    #[cfg(test)]
    pub fn add(&self, sources: Vec<String>, dest: String, kind: &str) -> u64 {
        self.add_with(sources, dest, kind, false)
    }

    pub fn add_with(&self, sources: Vec<String>, dest: String, kind: &str, verify: bool) -> u64 {
        self.push(sources, dest, kind, verify, vec![])
    }

    /// What Windows refused in a finished job, and whether it was a copy: for doing it as administrator.
    pub fn denied(&self, id: u64) -> Option<(Vec<(String, String)>, bool)> {
        self.with(id, |j| matches!(j.status.as_str(), "done" | "stopped").then(|| (j.denied.clone(), j.copy)))?
    }

    /// Those were done as administrator: they no longer count as errors.
    pub fn denied_done(&self, id: u64) {
        self.with(id, |j| {
            let n = j.denied.len() as u64;
            let mine: std::collections::HashSet<_> = j.denied.iter().map(|(s, _)| s.clone()).collect();
            j.errors.retain(|e| !mine.iter().any(|s| e.starts_with(s.as_str()) || e.contains(&format!("{s}:"))));
            j.error_count = j.error_count.saturating_sub(n);
            j.denied.clear();
            j.denied_count = 0;
        });
        self.emit(true);
    }

    /// A new job for what was stuck in a finished one, which then leaves the list.
    pub fn retry(&self, id: u64) -> Option<u64> {
        let (dest, kind, verify, again) =
            self.with(id, |j| matches!(j.status.as_str(), "done" | "stopped").then(|| (j.dest.clone(), j.kind.clone(), j.verify, std::mem::take(&mut j.stuck))))??;
        if again.is_empty() {
            return None;
        }
        self.clear(Some(id));
        let sources = again.iter().map(|s| s.source.to_string_lossy().into_owned()).collect();
        Some(self.push(sources, dest, &kind, verify, again))
    }

    fn push(&self, sources: Vec<String>, dest: String, kind: &str, verify: bool, again: Vec<Stuck>) -> u64 {
        let paths: Vec<&str> = sources.iter().map(String::as_str).chain(Some(dest.as_str())).collect();
        let disks = disks::of(&paths);
        self.push_on(sources, dest, kind, verify, again, disks)
    }

    fn push_on(&self, sources: Vec<String>, dest: String, kind: &str, verify: bool, again: Vec<Stuck>, disks: Vec<String>) -> u64 {
        let copy = kind != "move";
        let kind = kind.to_string();
        let id;
        {
            let mut s = self.lock();
            s.next += 1;
            id = s.next;
            s.jobs.push_back(Job {
                id, copy, kind, dest, sources, status: "queued".into(), total_bytes: 0, done_bytes: 0, total_files: 0, done_files: 0,
                skipped: 0, current: String::new(), bytes_per_sec: 0, error_count: 0, errors: vec![], stuck: vec![], stuck_count: 0, denied: vec![], denied_count: 0, again, results: vec![], moved_from: vec![],
                merged: vec![], replaced: vec![], conflict: None, verify, verified: 0, mismatched: 0, pause: false, cancel: false, answer: None, for_all: None, sample: (None, 0), disks,
            });
        }
        self.emit(true);
        self.start_ready();
        id
    }

    fn with<R>(&self, id: u64, f: impl FnOnce(&mut Job) -> R) -> Option<R> {
        let mut s = self.lock();
        s.jobs.iter_mut().find(|j| j.id == id).map(f)
    }

    pub fn pause(&self, id: u64, pause: bool) {
        self.with(id, |j| {
            j.pause = pause;
            if j.status == "running" || j.status == "paused" {
                j.status = if pause { "paused" } else { "running" }.into();
            }
        });
        self.0.cv.notify_all();
        self.emit(true);
    }

    pub fn cancel(&self, id: u64) {
        self.with(id, |j| {
            j.cancel = true;
            j.pause = false;
            if j.status == "queued" {
                j.status = "stopped".into();
            }
        });
        self.0.cv.notify_all();
        self.emit(true);
    }

    pub fn resolve(&self, id: u64, choice: Choice, all: bool) {
        self.with(id, |j| {
            j.answer = Some(choice);
            if all {
                j.for_all = Some(choice);
            }
        });
        self.0.cv.notify_all();
    }

    /// Removes finished jobs from the list.
    pub fn clear(&self, id: Option<u64>) {
        self.lock().jobs.retain(|j| !(matches!(j.status.as_str(), "done" | "stopped") && id.is_none_or(|i| i == j.id)));
        self.emit(true);
    }

    fn cancelled(&self, id: u64) -> bool {
        self.with(id, |j| j.cancel).unwrap_or(true)
    }

    /// Waits while the job is paused. Returns false if it was stopped.
    fn wait_if_paused(&self, id: u64) -> bool {
        let mut s = self.lock();
        loop {
            let Some(j) = s.jobs.iter().find(|j| j.id == id) else { return false };
            if j.cancel {
                return false;
            }
            if !j.pause {
                return true;
            }
            s = self.0.cv.wait_timeout(s, Duration::from_millis(300)).unwrap().0;
        }
    }

    /// An error; when it is Windows refusing access on this PC, the item is kept for doing it as administrator.
    fn failed(&self, id: u64, s: &Path, target: &Path, shown: &Path, e: std::io::Error) {
        let local = |p: &Path| !crate::recycle::is_remote_path(&p.to_string_lossy());
        if e.kind() == std::io::ErrorKind::PermissionDenied && local(s) && local(target) {
            self.with(id, |j| {
                j.denied_count += 1;
                j.denied.push((s.to_string_lossy().into_owned(), target.to_string_lossy().into_owned()));
            });
        }
        self.error(id, format!("{}: {}", shown.display(), crate::friendly(e)));
    }

    fn error(&self, id: u64, msg: String) {
        self.with(id, |j| {
            j.error_count += 1;
            if j.errors.len() < 100 {
                j.errors.push(msg);
            }
        });
    }

    /// Whether a program has `p` open, after a short wait: a virus scanner or OneDrive often has a file open for just a
    /// moment. Only the first few wait, so a folder full of open files doesn't take minutes.
    fn still_busy(&self, id: u64, p: &Path, copy: bool) -> bool {
        if !busy(p, copy) {
            return false;
        }
        if self.with(id, |j| j.stuck.len()).unwrap_or(0) < 5 {
            std::thread::sleep(Duration::from_millis(300));
            return busy(p, copy);
        }
        true
    }

    fn stuck(&self, id: u64, s: Stuck) {
        self.with(id, |j| {
            j.error_count += 1;
            j.stuck_count += 1;
            j.stuck.push(s);
        });
    }

    fn progress(&self, id: u64, add_bytes: u64, current: Option<&str>) {
        self.with(id, |j| {
            j.done_bytes += add_bytes;
            if let Some(c) = current {
                j.current = c.to_string();
            }
            let now = Instant::now();
            match j.sample.0 {
                Some(t) if now.duration_since(t) >= Duration::from_millis(1000) => {
                    let secs = now.duration_since(t).as_secs_f64();
                    let rate = (j.done_bytes.saturating_sub(j.sample.1)) as f64 / secs;
                    j.bytes_per_sec = if j.bytes_per_sec == 0 { rate as u64 } else { (j.bytes_per_sec as f64 * 0.6 + rate * 0.4) as u64 };
                    j.sample = (Some(now), j.done_bytes);
                }
                None => j.sample = (Some(now), j.done_bytes),
                _ => {}
            }
        });
        self.emit(false);
    }

    /// Asks the window what to do with an existing name, and waits for the answer.
    fn decide(&self, id: u64, src: &Path, dst: &Path) -> Option<Choice> {
        let sm = std::fs::metadata(src).ok();
        let info = (sm.as_ref().map_or(0, |m| m.len()), sm.as_ref().map_or(0, modified_ms), sm.as_ref().is_some_and(|m| m.is_dir()));
        self.decide_info(id, info, dst)
    }

    /// Like `decide`, for a source that isn't a file on disk (an entry in a ZIP): its (size, modified ms, is folder).
    fn decide_info(&self, id: u64, src: (u64, u64, bool), dst: &Path) -> Option<Choice> {
        if let Some(all) = self.with(id, |j| j.for_all).flatten() {
            return Some(all);
        }
        let dm = std::fs::metadata(dst).ok();
        let c = Conflict {
            name: dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            dest_dir: dst.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            src_size: src.0,
            src_modified: src.1,
            dst_size: dm.as_ref().map_or(0, |m| m.len()),
            dst_modified: dm.as_ref().map_or(0, modified_ms),
            src_dir: src.2,
            dst_dir: dm.as_ref().is_some_and(|m| m.is_dir()),
        };
        self.with(id, |j| {
            j.conflict = Some(c);
            j.answer = None;
            j.status = "waiting".into();
        });
        self.emit(true);
        let mut s = self.lock();
        let answer = loop {
            let Some(j) = s.jobs.iter_mut().find(|j| j.id == id) else { break None };
            if j.cancel {
                break None;
            }
            if let Some(a) = j.answer.take() {
                j.conflict = None;
                j.status = if j.pause { "paused" } else { "running" }.into();
                break Some(a);
            }
            s = self.0.cv.wait_timeout(s, Duration::from_millis(500)).unwrap().0;
        };
        drop(s);
        self.emit(true);
        answer
    }

    /// Starts every waiting job whose disks are free: not used by a job that runs, and not by a job that has waited
    /// longer (so a later job never gets ahead of an earlier one on the same disk).
    fn start_ready(&self) {
        let ready: Vec<u64> = {
            let mut s = self.lock();
            let mut taken: Vec<String> = s.jobs.iter().filter(|j| !matches!(j.status.as_str(), "queued" | "done" | "stopped")).flat_map(|j| j.disks.clone()).collect();
            let mut ready = Vec::new();
            for j in s.jobs.iter_mut().filter(|j| j.status == "queued") {
                if !j.disks.iter().any(|d| taken.contains(d)) {
                    j.status = "counting".into();
                    ready.push(j.id);
                }
                taken.extend(j.disks.iter().cloned());
            }
            ready
        };
        for id in ready {
            let q = self.clone();
            std::thread::spawn(move || q.work(id));
        }
    }

    fn work(&self, id: u64) {
        self.emit(true);
        self.run(id);
        self.with(id, |j| {
            j.status = if j.cancel { "stopped" } else { "done" }.into();
            j.conflict = None;
            j.current.clear();
        });
        self.emit(true);
        self.start_ready();
    }

    fn run(&self, id: u64) {
        let Some((sources, dest, copy, kind)) = self.with(id, |j| (j.sources.clone(), j.dest.clone(), j.copy, j.kind.clone())) else { return };
        if kind == "compress" {
            return self.compress(id, &sources, &dest);
        }
        let (files, bytes) = archive_jobs::count(&sources, kind == "extract");
        self.with(id, |j| {
            j.total_files = files;
            j.total_bytes = bytes;
            j.status = "running".into();
        });
        self.emit(true);
        let again = self.with(id, |j| std::mem::take(&mut j.again)).unwrap_or_default();
        if !again.is_empty() {
            return self.run_again(id, again, copy);
        }
        let d = PathBuf::from(&dest);
        for src in &sources {
            if self.cancelled(id) {
                return;
            }
            let s = PathBuf::from(src);
            // Extracting: a ZIP goes through Files itself, other archives through 7-Zip or tar.
            if kind == "extract" && s.is_file() && crate::archive::is_archive(&s) {
                if crate::archive::is_zip(&s) {
                    self.extract_zip(id, &s, "", &d);
                } else {
                    self.extract_external(id, &s, &d);
                }
                continue;
            }
            // Something inside a ZIP (dragged out, copied, or "Extract" on a folder in it).
            if !s.exists() {
                if let Some((zip, inner)) = crate::archive::split(src) {
                    self.extract_zip(id, &zip, &inner, &d);
                    continue;
                }
            }
            let Ok(name) = crate::name_of(&s) else {
                self.error(id, format!("{src}: a whole drive can't be copied or moved."));
                continue;
            };
            if crate::is_within(&d, &s) {
                self.error(id, format!("“{name}” can't be {} into itself.", if copy { "copied" } else { "moved" }));
                continue;
            }
            let same_folder = s.parent().is_some_and(|p| crate::same_path(p, &d));
            if same_folder && !copy {
                continue;
            }
            // Copying into the folder it's already in makes "name - Copy", like File Explorer.
            let target = if same_folder { crate::unique_path(&d, &name, s.is_dir(), true) } else { d.join(&name) };
            let merged = s.is_dir() && target.is_dir();
            match self.item(id, &s, &target, copy, &s, None) {
                Some(t) => self.with(id, |j| {
                    j.results.push(t.to_string_lossy().into_owned());
                    j.merged.push(merged);
                    if !copy {
                        j.moved_from.push(src.clone());
                    }
                }),
                None => None,
            };
        }
    }

    fn run_again(&self, id: u64, again: Vec<Stuck>, copy: bool) {
        for (i, a) in again.iter().enumerate() {
            if self.cancelled(id) {
                // Stopped: what wasn't tried can still be tried later.
                self.with(id, |j| {
                    j.stuck.extend(again[i..].iter().cloned());
                    j.stuck_count = j.stuck.len() as u64;
                    j.error_count += (again.len() - i) as u64;
                });
                return;
            }
            // Something inside a folder belongs to the folder's own undo step, so it doesn't get one of its own.
            let part = a.source != a.root || (a.source.is_dir() && a.target.is_dir());
            let Some(t) = self.item(id, &a.source, &a.target, copy, &a.root, a.replace.then_some(Choice::Replace)) else { continue };
            self.with(id, |j| {
                j.results.push(t.to_string_lossy().into_owned());
                j.merged.push(part);
                if !copy {
                    j.moved_from.push(a.source.to_string_lossy().into_owned());
                }
            });
            // The last file is out: the folders it was in go too, if nothing else is in them.
            if !copy {
                for dir in a.source.ancestors().skip(1).take_while(|p| p.starts_with(&a.root)) {
                    if std::fs::remove_dir(dir).is_err() {
                        break;
                    }
                }
            }
        }
    }

    /// Copies or moves one item to `target`, asking about conflicts (unless `choice` is already made). `root` is the
    /// item of the job it belongs to. Returns where it ended up (None = skipped/failed).
    fn item(&self, id: u64, s: &Path, target: &Path, copy: bool, root: &Path, choice: Option<Choice>) -> Option<PathBuf> {
        if !self.wait_if_paused(id) {
            return None;
        }
        let Ok(sm) = std::fs::symlink_metadata(s) else {
            self.error(id, format!("{}: it no longer exists.", s.display()));
            return None;
        };
        let src_dir = sm.is_dir();
        let mut target = target.to_path_buf();
        if let Ok(tm) = std::fs::symlink_metadata(&target) {
            // Two folders merge (their files may conflict one by one); anything else asks.
            if !(src_dir && tm.is_dir()) {
                // Asking about a file that can't be copied or moved anyway would be a waste of an answer.
                if !src_dir && self.still_busy(id, s, copy) {
                    self.stuck(id, Stuck { source: s.into(), file: s.into(), target, root: root.into(), replace: false });
                    return None;
                }
                let choice = match choice {
                    Some(c) => c,
                    None => self.decide(id, s, &target)?,
                };
                match choice {
                    Choice::Skip => {
                        let (f, b) = count(&[s.to_string_lossy().into_owned()]);
                        self.with(id, |j| {
                            j.skipped += f;
                            j.done_files += f;
                        });
                        self.progress(id, b, None);
                        return None;
                    }
                    Choice::Keep => {
                        let dir = target.parent().unwrap_or(Path::new("")).to_path_buf();
                        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        target = crate::unique_path(&dir, &name, src_dir, false);
                    }
                    Choice::Replace => {
                        if let Some(f) = crate::forcedel::in_use(&target) {
                            if self.still_busy(id, &f, false) {
                                self.stuck(id, Stuck { source: s.into(), file: f, target, root: root.into(), replace: true });
                                return None;
                            }
                        }
                        if let Err(e) = crate::discard_replaced(&target) {
                            self.error(id, format!("{}: couldn't replace it ({e}).", target.display()));
                            return None;
                        }
                        self.with(id, |j| j.replaced.push(target.to_string_lossy().into_owned()));
                    }
                }
            }
        }
        if !copy && !target.exists() {
            // Same drive: a move is just a rename, instant even for big folders.
            let mut moved = std::fs::rename(s, &target);
            if !src_dir && moved.is_err() && busy(s, false) {
                // Copying it and then failing to remove the original would leave two of them.
                if self.still_busy(id, s, false) {
                    self.stuck(id, Stuck { source: s.into(), file: s.into(), target, root: root.into(), replace: false });
                    return None;
                }
                moved = std::fs::rename(s, &target);
            }
            if moved.is_ok() {
                let (f, b) = count(&[target.to_string_lossy().into_owned()]);
                self.with(id, |j| j.done_files += f);
                self.progress(id, b, s.file_name().and_then(|n| n.to_str()));
                return Some(target);
            }
        }
        if src_dir {
            if let Err(e) = std::fs::create_dir_all(&target) {
                self.failed(id, s, &target, &target, e);
                return None;
            }
            let entries: Vec<_> = match std::fs::read_dir(s) {
                Ok(rd) => rd.flatten().collect(),
                Err(e) => {
                    self.failed(id, s, &target, s, e);
                    return None;
                }
            };
            for e in entries {
                if self.cancelled(id) {
                    return None;
                }
                self.item(id, &e.path(), &target.join(e.file_name()), copy, root, None);
            }
            if !copy {
                // Only goes if everything inside was moved. An empty one can be open too, as in a terminal that is in it.
                if std::fs::remove_dir(s).is_err_and(|e| is_locked(&e)) {
                    self.stuck(id, Stuck { source: s.into(), file: s.into(), target: target.clone(), root: root.into(), replace: false });
                }
            }
            return Some(target);
        }
        let label = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.progress(id, 0, Some(&label));
        let mut copied = copy_file(self, id, s, &target);
        if copied.as_ref().is_err_and(is_locked) && !self.still_busy(id, s, true) {
            copied = copy_file(self, id, s, &target);
        }
        match copied {
            Ok(()) => {
                if self.with(id, |j| j.verify).unwrap_or(false) {
                    self.progress(id, 0, Some(&format!("Checking {label}")));
                    match same_content(s, &target, || self.wait_if_paused(id)) {
                        Ok(true) => {
                            self.with(id, |j| j.verified += 1);
                        }
                        Ok(false) => {
                            let _ = std::fs::remove_file(&target);
                            self.with(id, |j| j.mismatched += 1);
                            self.error(id, format!("{}: the copy didn't match the original when it was read back, so the copy was removed{}.", s.display(), if copy { "" } else { " and the original kept" }));
                            return None;
                        }
                        Err(e) => {
                            let _ = std::fs::remove_file(&target);
                            if !self.cancelled(id) {
                                self.error(id, format!("{}: couldn't check the copy ({e}), so it was removed{}.", s.display(), if copy { "" } else { " and the original kept" }));
                            }
                            return None;
                        }
                    }
                }
                if !copy {
                    if let Err(e) = std::fs::remove_file(s) {
                        if is_locked(&e) && s.exists() {
                            // Opened while it was being copied. The original stays, so the copy goes.
                            let size = std::fs::metadata(&target).map_or(0, |m| m.len());
                            if std::fs::remove_file(&target).is_ok() {
                                self.with(id, |j| j.done_bytes = j.done_bytes.saturating_sub(size));
                                self.stuck(id, Stuck { source: s.into(), file: s.into(), target, root: root.into(), replace: false });
                                return None;
                            }
                        }
                        self.error(id, format!("{}: copied, but the original couldn't be removed ({}).", s.display(), crate::friendly(e)));
                    }
                }
                self.with(id, |j| j.done_files += 1);
                Some(target)
            }
            Err(e) => {
                if is_locked(&e) {
                    self.stuck(id, Stuck { source: s.into(), file: s.into(), target, root: root.into(), replace: false });
                } else if !self.cancelled(id) {
                    self.failed(id, s, &target, s, e);
                }
                None
            }
        }
    }
}

/// Reads both files and compares every byte (after a copy, to catch a bad disk, network or USB stick).
/// Ok(false) = they differ. Honors pause and stop.
fn same_content(a: &Path, b: &Path, go_on: impl Fn() -> bool) -> Result<bool, String> {
    use std::io::Read;
    let (ma, mb) = (std::fs::metadata(a).map_err(crate::friendly)?, std::fs::metadata(b).map_err(crate::friendly)?);
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let mut fa = std::fs::File::open(a).map_err(crate::friendly)?;
    let mut fb = std::fs::File::open(b).map_err(crate::friendly)?;
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        if !go_on() {
            return Err("stopped".into());
        }
        let n = read_full(&mut fa, &mut ba).map_err(crate::friendly)?;
        let m = read_full(&mut fb, &mut bb).map_err(crate::friendly)?;
        if n != m || ba[..n] != bb[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
    fn read_full(f: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match f.read(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        Ok(n)
    }
}

/// Files and bytes under these paths (folders counted recursively).
pub(crate) fn count(paths: &[String]) -> (u64, u64) {
    let (mut files, mut bytes) = (0u64, 0u64);
    let mut stack: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    while let Some(p) = stack.pop() {
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else {
            files += 1;
            bytes += m.len();
        }
    }
    (files, bytes)
}

/// Copies one file with Windows' CopyFileEx (keeps dates and attributes like File Explorer), reporting progress
/// and honoring pause and stop between chunks.
#[cfg(windows)]
fn copy_file(q: &Queue, id: u64, src: &Path, dst: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::CopyFileExW;
    const COPY_FILE_FAIL_IF_EXISTS: u32 = 1;
    struct Ctx<'a> {
        q: &'a Queue,
        id: u64,
        reported: u64,
    }
    unsafe extern "system" fn cb(
        _total: i64,
        done: i64,
        _ss: i64,
        _sd: i64,
        _n: u32,
        _reason: u32,
        _h1: windows_sys::Win32::Foundation::HANDLE,
        _h2: windows_sys::Win32::Foundation::HANDLE,
        data: *const std::ffi::c_void,
    ) -> u32 {
        const CONTINUE: u32 = 0;
        const CANCEL: u32 = 1;
        let ctx = &mut *(data as *mut Ctx);
        let done = done.max(0) as u64;
        if done > ctx.reported {
            ctx.q.progress(ctx.id, done - ctx.reported, None);
            ctx.reported = done;
        }
        if ctx.q.wait_if_paused(ctx.id) {
            CONTINUE
        } else {
            CANCEL
        }
    }
    let w = |p: &Path| -> Vec<u16> { p.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect() };
    let (s, d) = (w(src), w(dst));
    let mut ctx = Ctx { q, id, reported: 0 };
    let ok = unsafe { CopyFileExW(s.as_ptr(), d.as_ptr(), Some(cb), &mut ctx as *mut Ctx as *const _, std::ptr::null_mut(), COPY_FILE_FAIL_IF_EXISTS) };
    if ok != 0 {
        // Empty files never call back; count what's left so the bar ends at 100 %.
        let size = std::fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
        if size > ctx.reported {
            q.progress(id, size - ctx.reported, None);
        }
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    let _ = std::fs::remove_file(dst); // no half-copied files left behind
    Err(e)
}

#[cfg(not(windows))]
fn copy_file(q: &Queue, id: u64, src: &Path, dst: &Path) -> std::io::Result<()> {
    let n = std::fs::copy(src, dst)?;
    q.progress(id, n, None);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Waits until the job finishes or asks a question (and hasn't been answered yet).
    fn wait_done(q: &Queue, id: u64) -> Job {
        for _ in 0..200 {
            let j = q.list().into_iter().find(|j| j.id == id).unwrap();
            if j.status == "done" || j.status == "stopped" {
                return j;
            }
            if j.conflict.is_some() && j.answer.is_none() && j.for_all.is_none() {
                return j;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("job didn't finish: {:?}", q.list().into_iter().find(|j| j.id == id));
    }

    #[test]
    fn jobs_on_other_disks_run_at_the_same_time() {
        let d = std::env::temp_dir().join(format!("files-disks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for o in ["A", "B", "C"] {
            std::fs::create_dir_all(d.join(o)).unwrap();
        }
        std::fs::write(d.join("x.txt"), "x").unwrap();
        std::fs::write(d.join("A/x.txt"), "old").unwrap();
        let q = Queue::default();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();
        let on = |dest: &str, disk: &[&str]| q.push_on(vec![s("x.txt")], s(dest), "copy", false, vec![], disk.iter().map(|x| x.to_string()).collect());
        // The first job waits for an answer and keeps disk 1 busy meanwhile.
        let first = on("A", &["disk:0", "disk:1"]);
        assert!(wait_done(&q, first).conflict.is_some());
        let same = on("B", &["disk:1"]);
        let other = on("C", &["disk:2"]);
        assert_eq!(wait_done(&q, other).status, "done");
        assert!(d.join("C/x.txt").exists());
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(q.list().into_iter().find(|j| j.id == same).unwrap().status, "queued", "same disk: it waits");
        // A later job on a free disk, but behind a waiting one on the same disk, waits too.
        let behind = on("C", &["disk:1", "disk:3"]);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(q.list().into_iter().find(|j| j.id == behind).unwrap().status, "queued");
        q.resolve(first, Choice::Skip, false);
        assert_eq!(wait_done(&q, same).status, "done");
        assert!(d.join("B/x.txt").exists());
        let j = wait_done(&q, behind);
        assert!(j.conflict.is_some(), "{j:?}");
        q.cancel(behind);
        let stopped = (0..100).any(|_| { std::thread::sleep(Duration::from_millis(25)); q.list().iter().any(|j| j.id == behind && j.status == "stopped") });
        assert!(stopped, "Stop ends a job that waits for an answer");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn open_files_stay_whole_and_can_be_tried_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = std::env::temp_dir().join(format!("files-stuck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();
        // share 0 = nobody else may even read it, 1 = others may read it but not move it.
        let hold = |p: &str, share: u32| std::fs::OpenOptions::new().read(true).share_mode(share).open(d.join(p)).unwrap();
        let read = |p: &str| std::fs::read_to_string(d.join(p)).unwrap();
        std::fs::create_dir_all(d.join("Out")).unwrap();
        std::fs::create_dir_all(d.join("dir").join("sub")).unwrap();
        std::fs::write(d.join("a.txt"), "new").unwrap();
        std::fs::write(d.join("dir/one.txt"), "1").unwrap();
        std::fs::write(d.join("dir/sub/plan.txt"), "p").unwrap();
        let q = Queue::default();

        // Copying a file nobody may read: nothing is left in the destination, and trying again copies it.
        let h = hold("a.txt", 0);
        let j = wait_done(&q, q.add(vec![s("a.txt")], s("Out"), "copy"));
        assert_eq!((j.error_count, j.stuck.len(), j.errors.len(), j.results.len()), (1, 1, 0, 0), "{j:?}");
        assert!(!d.join("Out/a.txt").exists());
        drop(h);
        let again = q.retry(j.id).unwrap();
        assert!(q.retry(j.id).is_none() && q.list().iter().all(|x| x.id != j.id), "once");
        let j = wait_done(&q, again);
        assert_eq!((j.error_count, j.done_files, j.merged.clone()), (0, 1, vec![false]), "{j:?}");
        assert_eq!(read("Out/a.txt"), "new");

        // Moving a folder with an open file in it: the rest goes, that file stays only where it was.
        let h = hold("dir/sub/plan.txt", 1);
        let j = wait_done(&q, q.add(vec![s("dir")], s("Out"), "move"));
        assert_eq!((j.error_count, j.stuck.len()), (1, 1), "{j:?}");
        assert!(j.stuck[0].file.ends_with("plan.txt"));
        assert!(d.join("Out/dir/one.txt").exists() && !d.join("dir/one.txt").exists());
        assert!(!d.join("Out/dir/sub/plan.txt").exists() && d.join("dir/sub/plan.txt").exists());
        // Still open: stuck again. Then closed: it follows, and the empty folders are gone.
        let j = wait_done(&q, q.retry(j.id).unwrap());
        assert_eq!(j.stuck.len(), 1, "{j:?}");
        drop(h);
        let j = wait_done(&q, q.retry(j.id).unwrap());
        assert_eq!((j.error_count, j.merged.clone()), (0, vec![true]), "{j:?}");
        assert_eq!(read("Out/dir/sub/plan.txt"), "p");
        assert!(!d.join("dir").exists());

        // Replacing a file that is open: both stay as they are, and trying again doesn't ask a second time.
        std::fs::write(d.join("a.txt"), "newer").unwrap();
        let h = hold("Out/a.txt", 1);
        let id = q.add(vec![s("a.txt")], s("Out"), "copy");
        assert!(wait_done(&q, id).conflict.is_some());
        q.resolve(id, Choice::Replace, false);
        let j = wait_done(&q, id);
        assert_eq!((j.stuck.len(), j.replaced.len()), (1, 0), "{j:?}");
        assert!(j.stuck[0].file.ends_with("Out\\a.txt") && read("Out/a.txt") == "new");
        drop(h);
        let j = wait_done(&q, q.retry(id).unwrap());
        assert_eq!((j.status.as_str(), j.error_count, j.replaced.len()), ("done", 0, 1), "{j:?}");
        assert_eq!(read("Out/a.txt"), "newer");

        // An open source is found before anything is asked or replaced.
        let h = hold("a.txt", 1);
        let j = wait_done(&q, q.add(vec![s("a.txt")], s("Out"), "move"));
        assert!(j.conflict.is_none() && j.stuck.len() == 1 && d.join("Out/a.txt").exists(), "{j:?}");
        drop(h);

        // Open for a moment only: it still goes, without a word.
        std::fs::write(d.join("short.txt"), "x").unwrap();
        let h = hold("short.txt", 0);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(h);
        });
        let j = wait_done(&q, q.add(vec![s("short.txt")], s("Out"), "move"));
        assert_eq!((j.error_count, j.results.len()), (0, 1), "{j:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn verifies_copies_and_moves() {
        let d = std::env::temp_dir().join(format!("files-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Out")).unwrap();
        std::fs::write(d.join("a.bin"), vec![7u8; 3 << 20]).unwrap();
        std::fs::write(d.join("b.bin"), b"bbb").unwrap();
        let q = Queue::default();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();
        let id = q.add_with(vec![s("a.bin")], s("Out"), "copy", true);
        let j = wait_done(&q, id);
        assert_eq!((j.verified, j.mismatched, j.error_count), (1, 0, 0), "{j:?}");
        // A move to another folder on the same drive is a rename: nothing to read back.
        let id = q.add_with(vec![s("b.bin")], s("Out"), "move", true);
        let j = wait_done(&q, id);
        assert_eq!((j.verified, j.error_count), (0, 0), "{j:?}");
        assert!(d.join("Out/b.bin").exists() && !d.join("b.bin").exists());
        // The comparison itself spots a single changed byte and a different length.
        let mut other = vec![7u8; 3 << 20];
        other[2 << 20] = 8;
        std::fs::write(d.join("c.bin"), &other).unwrap();
        assert!(!same_content(&d.join("a.bin"), &d.join("c.bin"), || true).unwrap());
        std::fs::write(d.join("c.bin"), b"short").unwrap();
        assert!(!same_content(&d.join("a.bin"), &d.join("c.bin"), || true).unwrap());
        assert!(same_content(&d.join("a.bin"), &d.join("Out/a.bin"), || true).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copies_moves_and_asks_about_conflicts() {
        let d = std::env::temp_dir().join(format!("files-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Src/sub")).unwrap();
        std::fs::create_dir_all(d.join("Out")).unwrap();
        std::fs::write(d.join("Src/a.txt"), b"new").unwrap();
        std::fs::write(d.join("Src/sub/b.txt"), b"bbb").unwrap();
        std::fs::write(d.join("one.txt"), b"1").unwrap();
        let q = Queue::default();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();

        // Plain copy of a folder.
        let id = q.add(vec![s("Src")], s("Out"), "copy");
        let j = wait_done(&q, id);
        assert_eq!((j.status.as_str(), j.done_files, j.done_bytes, j.error_count), ("done", 2, 6, 0), "{j:?}");
        assert_eq!(std::fs::read(d.join("Out/Src/sub/b.txt")).unwrap(), b"bbb");

        // Copy again: the folders merge and a.txt conflicts. Keep both for all.
        std::fs::write(d.join("Out/Src/a.txt"), b"old").unwrap();
        let id = q.add(vec![s("Src")], s("Out"), "copy");
        let j = wait_done(&q, id);
        let c = j.conflict.expect("a.txt should conflict");
        assert_eq!(c.name, "a.txt");
        q.resolve(id, Choice::Keep, true);
        let j = wait_done(&q, id);
        assert_eq!(j.status, "done", "{j:?}");
        assert_eq!(std::fs::read(d.join("Out/Src/a.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(d.join("Out/Src/a (2).txt")).unwrap(), b"new");

        // Skip leaves the old file.
        let id = q.add(vec![s("Src/a.txt")], s("Out/Src"), "copy");
        assert!(wait_done(&q, id).conflict.is_some());
        q.resolve(id, Choice::Skip, false);
        let j = wait_done(&q, id);
        assert_eq!((j.skipped, j.results.len()), (1, 0), "{j:?}");

        // Duplicate in the same folder: "name - Copy", no question.
        let id = q.add(vec![s("one.txt")], d.to_string_lossy().into_owned(), "copy");
        assert_eq!(wait_done(&q, id).status, "done");
        assert!(d.join("one - Copy.txt").exists());

        // Move: the original is gone, and undo info is recorded.
        let id = q.add(vec![s("one.txt")], s("Out"), "move");
        let j = wait_done(&q, id);
        assert!(!d.join("one.txt").exists() && d.join("Out/one.txt").exists());
        assert_eq!(j.moved_from, vec![s("one.txt")]);

        // A folder can't go into itself.
        let id = q.add(vec![s("Src")], s("Src/sub"), "copy");
        assert_eq!(wait_done(&q, id).error_count, 1);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn compresses_and_extracts_zips() {
        let d = std::env::temp_dir().join(format!("files-zipq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Mappe æøå/indre")).unwrap();
        std::fs::create_dir_all(d.join("Out")).unwrap();
        std::fs::write(d.join("Mappe æøå/blåbær.txt"), b"jam").unwrap();
        std::fs::write(d.join("Mappe æøå/indre/x.bin"), vec![7u8; 3_000_000]).unwrap();
        let q = Queue::default();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();

        // Compress the folder into a ZIP.
        let id = q.add(vec![s("Mappe æøå")], s("Mappe æøå.zip"), "compress");
        let j = wait_done(&q, id);
        assert_eq!((j.status.as_str(), j.error_count, j.done_files), ("done", 0, 2), "{j:?}");
        let zip = d.join("Mappe æøå.zip");
        assert!(zip.is_file());

        // Browse it like a folder.
        let top = crate::archive::list(&zip, "").unwrap();
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].name, "Mappe æøå");
        let inner = crate::archive::list(&zip, "Mappe æøå").unwrap();
        let mut names: Vec<_> = inner.iter().map(|i| i.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["Mappe æøå/blåbær.txt", "Mappe æøå/indre"]);
        let (z, i) = crate::archive::split(&s("Mappe æøå.zip/Mappe æøå/blåbær.txt")).unwrap();
        assert_eq!((z, i.as_str()), (zip.clone(), "Mappe æøå/blåbær.txt"));

        // Extract everything into Out.
        let id = q.add(vec![zip.to_string_lossy().into_owned()], s("Out"), "extract");
        let j = wait_done(&q, id);
        assert_eq!((j.status.as_str(), j.error_count, j.done_files, j.done_bytes), ("done", 0, 2, 3_000_003), "{j:?}");
        assert_eq!(std::fs::read(d.join("Out/Mappe æøå/blåbær.txt")).unwrap(), b"jam");
        assert_eq!(std::fs::metadata(d.join("Out/Mappe æøå/indre/x.bin")).unwrap().len(), 3_000_000);
        assert_eq!(j.results, vec![d.join("Out").join("Mappe æøå").to_string_lossy().into_owned()]);

        // Copy one folder out of the ZIP (like dragging it out): it lands as Out2/indre.
        std::fs::create_dir_all(d.join("Out2")).unwrap();
        let id = q.add(vec![s("Mappe æøå.zip/Mappe æøå/indre")], s("Out2"), "copy");
        let j = wait_done(&q, id);
        assert_eq!((j.status.as_str(), j.error_count), ("done", 0), "{j:?}");
        assert_eq!(std::fs::metadata(d.join("Out2/indre/x.bin")).unwrap().len(), 3_000_000);

        // Extracting again asks about the existing file; Skip for all.
        let id = q.add(vec![s("Mappe æøå.zip/Mappe æøå/blåbær.txt")], s("Out2"), "copy");
        let j = wait_done(&q, id);
        assert_eq!((j.done_files, j.status.as_str()), (1, "done"));
        let id = q.add(vec![s("Mappe æøå.zip/Mappe æøå/blåbær.txt")], s("Out2"), "copy");
        let j = wait_done(&q, id);
        assert!(j.conflict.is_some(), "{j:?}");
        q.resolve(id, Choice::Skip, true);
        let j = wait_done(&q, id);
        assert_eq!((j.skipped, j.status.as_str()), (1, "done"), "{j:?}");
        std::fs::remove_dir_all(&d).ok();
    }
}
