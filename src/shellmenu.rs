//! Keeps the Windows right-click menu working when a program's menu extension hangs.
//!
//! The menu is built on a thread of its own, because its Windows objects belong to the thread that made them.
//! That thread runs code from other programs. When it gets stuck it can't be stopped safely, so it is left alone
//! and a new thread takes over. Kinds of files that get stuck are left out until the stuck thread answers.

use crate::shell::ShellItem;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

type Res<T> = Result<T, String>;

/// What a menu thread does. Made on that thread and never leaves it.
pub trait Backend {
    /// Builds the menu and keeps it until the next one.
    fn build(&mut self, paths: &[String], background: bool, hwnd: isize) -> Res<Vec<ShellItem>>;
    /// Runs an item of the menu built last.
    fn invoke(&mut self, id: u32, hwnd: isize) -> Res<()>;
    /// Called many times a second between jobs.
    fn idle(&mut self);
}

pub struct Limits {
    /// A menu that takes this long counts as stuck.
    pub stuck: Duration,
    /// A new menu waits this long for one that is still being built, then gets a thread of its own.
    pub wait_menu: Duration,
    /// Same, when the thread is running an item. That can show a window and take minutes.
    pub wait_invoke: Duration,
    /// A kind of file that got stuck is tried again after this, even if the old thread never answers.
    pub retry: Duration,
    /// How long to wait for an item to finish.
    pub invoke: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            stuck: Duration::from_secs(10),
            wait_menu: Duration::from_secs(2),
            wait_invoke: Duration::from_millis(300),
            retry: Duration::from_secs(60),
            invoke: Duration::from_secs(120),
        }
    }
}

/// Stuck threads can't be ended, so there is a limit to how many may pile up.
const MAX_STUCK: usize = 8;
const MAX_STUCK_KIND: usize = 3;
/// Menus whose items can still be picked.
const KEEP: usize = 4;

pub const NOT_ANSWERING: &str = "Another program's menu items aren't answering.";
const GONE: &str = "That menu is no longer available. Right-click again.";

enum Task {
    Menu { paths: Vec<String>, background: bool, token: u32, reply: Sender<Res<Vec<ShellItem>>> },
    Invoke { token: u32, id: u32, reply: Sender<Res<()>> },
}

struct Job {
    id: u64,
    hwnd: isize,
    /// Set when nobody waits for it any more, so it isn't started.
    dropped: Arc<AtomicBool>,
    task: Task,
}

#[derive(Clone, Copy)]
struct Busy {
    job: u64,
    since: Instant,
    invoke: bool,
}

#[derive(Clone)]
struct Worker {
    tx: Sender<Job>,
    busy: Arc<Mutex<Option<Busy>>>,
}

struct Stuck {
    kind: String,
    job: u64,
    since: Instant,
    busy: Arc<Mutex<Option<Busy>>>,
}

struct State {
    current: Worker,
    /// The last menus, by token, with the thread that holds each.
    menus: VecDeque<(u32, Worker)>,
    stuck: Vec<Stuck>,
}

pub struct Menus {
    make: fn() -> Box<dyn Backend>,
    limits: Limits,
    next: AtomicU64,
    state: Mutex<State>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn start(make: fn() -> Box<dyn Backend>) -> Worker {
    let (tx, rx): (Sender<Job>, Receiver<Job>) = channel();
    let busy = Arc::new(Mutex::new(None));
    let state = busy.clone();
    std::thread::spawn(move || {
        let mut b = make();
        let (mut held, mut ran) = (0, false);
        loop {
            b.idle();
            let job = match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(j) => j,
                Err(RecvTimeoutError::Timeout) => continue,
                // Replaced. Windows opened by its items (Properties, for example) may still need this thread.
                Err(RecvTimeoutError::Disconnected) if ran => {
                    std::thread::sleep(Duration::from_millis(40));
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if job.dropped.load(Ordering::Acquire) {
                continue;
            }
            let invoke = matches!(job.task, Task::Invoke { .. });
            *locked(&state) = Some(Busy { job: job.id, since: Instant::now(), invoke });
            match job.task {
                Task::Menu { paths, background, token, reply } => {
                    held = 0;
                    let r = b.build(&paths, background, job.hwnd).map(|mut items| {
                        held = token;
                        stamp(&mut items, token);
                        items
                    });
                    *locked(&state) = None;
                    let _ = reply.send(r);
                }
                Task::Invoke { token, id, reply } => {
                    let r = if token == held {
                        ran = true;
                        b.invoke(id, job.hwnd)
                    } else {
                        Err(GONE.into())
                    };
                    *locked(&state) = None;
                    let _ = reply.send(r);
                }
            }
        }
    });
    Worker { tx, busy }
}

/// Puts the menu's token in every item's id, so an item can only run in the menu it came from.
fn stamp(items: &mut [ShellItem], token: u32) {
    for it in items {
        if it.id != 0 {
            it.id = token << 16 | (it.id & 0xFFFF);
        }
        stamp(&mut it.children, token);
    }
}

/// What a menu depends on: the folder background, or the kinds of the files.
fn kind_of(paths: &[String], background: bool) -> String {
    if background {
        return "background".into();
    }
    let mut v: Vec<String> = paths.iter().map(|p| Path::new(p).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()).collect();
    v.sort();
    v.dedup();
    v.join("|")
}

impl Menus {
    pub fn new(make: fn() -> Box<dyn Backend>, limits: Limits) -> Menus {
        let state = State { current: start(make), menus: VecDeque::new(), stuck: Vec::new() };
        Menus { make, limits, next: AtomicU64::new(1), state: Mutex::new(state) }
    }

    /// Builds the menu for `paths`. Blocks until it is there, or until it counts as stuck.
    pub fn menu(&self, paths: &[String], background: bool, hwnd: isize) -> Res<Vec<ShellItem>> {
        let kind = kind_of(paths, background);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let token = (id % 0xFFFF) as u32 + 1;
        {
            let mut s = locked(&self.state);
            s.stuck.retain(|x| locked(&x.busy).is_some_and(|b| b.job == x.job)); // the others answered after all
            let same: Vec<&Stuck> = s.stuck.iter().filter(|x| x.kind == kind).collect();
            if s.stuck.len() >= MAX_STUCK || same.len() >= MAX_STUCK_KIND || same.iter().any(|x| x.since.elapsed() < self.limits.retry) {
                return Err(NOT_ANSWERING.into());
            }
        }
        loop {
            let worker = self.free_worker();
            let (reply, answer) = channel();
            let dropped = Arc::new(AtomicBool::new(false));
            let task = Task::Menu { paths: paths.to_vec(), background, token, reply };
            if worker.tx.send(Job { id, hwnd, dropped: dropped.clone(), task }).is_err() {
                self.replace(&worker); // its thread ended
                continue;
            }
            loop {
                match answer.recv_timeout(Duration::from_millis(50)) {
                    Ok(r) => {
                        if r.is_ok() {
                            let mut s = locked(&self.state);
                            s.menus.push_back((token, worker.clone()));
                            while s.menus.len() > KEEP {
                                s.menus.pop_front();
                            }
                        }
                        return r;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        self.replace(&worker);
                        return Err("The Windows menu couldn't be built.".into());
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let now = *locked(&worker.busy);
                match now {
                    Some(b) if b.job == id => {
                        if b.since.elapsed() >= self.limits.stuck {
                            locked(&self.state).stuck.push(Stuck { kind, job: id, since: Instant::now(), busy: worker.busy.clone() });
                            self.replace(&worker);
                            return Err(NOT_ANSWERING.into());
                        }
                    }
                    Some(b) if self.too_long(&b) => {
                        dropped.store(true, Ordering::Release);
                        break; // try again on another thread
                    }
                    _ => {}
                }
            }
        }
    }

    /// Runs an item from a menu returned by `menu`.
    pub fn invoke(&self, id: u32, hwnd: isize) -> Res<()> {
        let token = id >> 16;
        let worker = locked(&self.state).menus.iter().find(|m| m.0 == token).map(|m| m.1.clone()).ok_or(GONE)?;
        if locked(&worker.busy).is_some_and(|b| !b.invoke) {
            return Err(GONE.into()); // already building the next menu, which replaces this one
        }
        let (reply, answer) = channel();
        let job = self.next.fetch_add(1, Ordering::Relaxed);
        worker
            .tx
            .send(Job { id: job, hwnd, dropped: Arc::default(), task: Task::Invoke { token, id: id & 0xFFFF, reply } })
            .map_err(|_| GONE.to_string())?;
        answer.recv_timeout(self.limits.invoke).map_err(|_| "Windows didn't finish that action.".to_string())?
    }

    fn too_long(&self, b: &Busy) -> bool {
        b.since.elapsed() >= if b.invoke { self.limits.wait_invoke } else { self.limits.wait_menu }
    }

    /// The current thread, or a new one when it has been busy for too long.
    fn free_worker(&self) -> Worker {
        let mut s = locked(&self.state);
        let busy = *locked(&s.current.busy);
        if busy.is_some_and(|b| self.too_long(&b)) {
            s.current = start(self.make);
        }
        s.current.clone()
    }

    fn replace(&self, old: &Worker) {
        let mut s = locked(&self.state);
        if Arc::ptr_eq(&s.current.busy, &old.busy) {
            s.current = start(self.make);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static HANG: AtomicBool = AtomicBool::new(false);
    static BLOCK: AtomicBool = AtomicBool::new(false);
    static RAN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Fake(String);
    impl Backend for Fake {
        fn build(&mut self, paths: &[String], _: bool, _: isize) -> Res<Vec<ShellItem>> {
            self.0 = paths[0].clone();
            while paths[0].ends_with(".bad") && HANG.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let item = |id, children| ShellItem { id, label: paths[0].clone(), verb: String::new(), disabled: false, separator: false, children };
            Ok(vec![item(1, vec![]), item(0, vec![item(2, vec![])])])
        }
        fn invoke(&mut self, id: u32, _: isize) -> Res<()> {
            locked(&RAN).push(format!("{}#{id}", self.0));
            while id == 2 && BLOCK.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }
        fn idle(&mut self) {}
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn recovers_from_a_hanging_menu() {
        let limits = Limits { stuck: ms(600), wait_menu: ms(150), wait_invoke: ms(100), retry: ms(1500), invoke: ms(5000) };
        let m = Arc::new(Menus::new(|| Box::new(Fake(String::new())), limits));
        let menu = |p: &str| m.menu(&[p.to_string()], false, 0);

        // Items run in the menu they came from, also when another menu was built since on another thread.
        let a = menu("a.txt").unwrap();
        m.invoke(a[0].id, 0).unwrap();
        BLOCK.store(true, Ordering::SeqCst);
        let (m2, sub) = (m.clone(), a[1].children[0].id);
        let long = std::thread::spawn(move || m2.invoke(sub, 0));
        std::thread::sleep(ms(30));
        let t = Instant::now();
        let b = menu("b.txt").unwrap(); // an open dialog doesn't hold up the next menu
        assert!(t.elapsed() < ms(500), "{:?}", t.elapsed());
        m.invoke(b[0].id, 0).unwrap();
        BLOCK.store(false, Ordering::SeqCst);
        long.join().unwrap().unwrap();
        m.invoke(a[0].id, 0).unwrap();
        assert_eq!(*locked(&RAN), ["a.txt#1", "a.txt#2", "b.txt#1", "a.txt#1"]);
        // A menu that was replaced on its own thread can't run another menu's item.
        menu("c.txt").unwrap();
        assert_eq!(m.invoke(b[0].id, 0).unwrap_err(), GONE);

        // One kind hangs: others wait only briefly, and the stuck kind is answered at once the next time.
        HANG.store(true, Ordering::SeqCst);
        let m2 = m.clone();
        let first = std::thread::spawn(move || m2.menu(&["x.bad".to_string()], false, 0));
        std::thread::sleep(ms(30));
        let t = Instant::now();
        assert!(menu("d.txt").is_ok());
        assert!(t.elapsed() < ms(450), "{:?}", t.elapsed());
        assert_eq!(first.join().unwrap().err().unwrap(), NOT_ANSWERING);
        let t = Instant::now();
        assert_eq!(menu("y.bad").err().unwrap(), NOT_ANSWERING);
        assert!(menu("e.txt").is_ok());
        assert!(t.elapsed() < ms(300), "{:?}", t.elapsed());
        assert_eq!(locked(&m.state).stuck.len(), 1);

        // Once the program answers, its menu is back by itself.
        HANG.store(false, Ordering::SeqCst);
        std::thread::sleep(ms(50));
        assert!(menu("y.bad").is_ok());
        assert!(locked(&m.state).stuck.is_empty());

        // One that never answers is retried now and then, but only a few threads are spent on it.
        HANG.store(true, Ordering::SeqCst);
        for _ in 0..MAX_STUCK_KIND {
            assert!(menu("z.bad").is_err());
            std::thread::sleep(ms(1550));
        }
        let t = Instant::now();
        assert!(menu("z.bad").is_err());
        assert!(t.elapsed() < ms(100));
        assert_eq!(locked(&m.state).stuck.len(), MAX_STUCK_KIND);
        assert!(menu("f.txt").is_ok());
        HANG.store(false, Ordering::SeqCst);
        std::thread::sleep(ms(50));
        assert!(menu("z.bad").is_ok());
    }
}
