//! The Explorer right-click menu is built in a hidden helper process, `files.exe --menu-host`.
//!
//! Building that menu loads other programs' menu extensions (DLLs) into the process that builds it. If one of them
//! crashes, only the helper goes down: the window shows a short message and the next right-click starts a new helper.
//! `shellmenu.rs` still handles one that hangs; each of its menu threads talks to a helper of its own.
//! One JSON request per line on the helper's stdin, one JSON reply per line on its stdout (as in `broker.rs`).

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::broker::{Reply, Request};
use crate::shell::ShellItem;
use crate::shellmenu::Backend;

type Res<T> = Result<T, String>;

pub const CRASHED: &str = "A program's right-click menu extension crashed. Files is fine; the menu couldn't be shown.";
const CRASHED_ACTION: &str = "A program's right-click menu extension crashed. Files is fine; that action couldn't finish.";
/// A menu that takes longer than this is given up on and its helper ended. `shellmenu` stops waiting long before.
const MENU_KILL: Duration = Duration::from_secs(30);

/* ---------- helper process side ---------- */

/// Runs the real menu for the window, until the window goes.
pub fn serve() -> i32 {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX};
        // A crashing extension should end this process at once, not sit behind a "stopped working" dialog.
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
    let (tx, rx) = channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
        // The window closed its end (it quit, or gave up on us): go, even if a stuck extension holds the other thread.
        std::process::exit(0);
    });
    let mut menu = crate::shell::windows_menu();
    let mut out = std::io::stdout();
    loop {
        menu.idle(); // keeps windows opened by menu items (Properties) answering
        let line = match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(l) => l,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return 0,
        };
        let r = serde_json::from_str::<Request>(&line).map_err(|e| format!("Bad request: {e}")).and_then(|req| {
            let get = |k: &str| req.args.get(k).cloned().unwrap_or(Value::Null);
            let hwnd = get("hwnd").as_i64().unwrap_or(0) as isize;
            match req.op.as_str() {
                "menu" => {
                    let paths: Vec<String> = serde_json::from_value(get("paths")).map_err(|e| format!("Bad request: {e}"))?;
                    let items = menu.build(&paths, get("background").as_bool().unwrap_or(false), hwnd)?;
                    serde_json::to_value(items).map_err(|e| e.to_string())
                }
                "invoke" => menu.invoke(get("id").as_u64().ok_or("Missing id.")? as u32, hwnd).map(|_| Value::Null),
                op => Err(format!("Unknown request {op}.")),
            }
        });
        let reply = match r {
            Ok(value) => Reply { ok: true, value, error: String::new() },
            Err(error) => Reply { ok: false, value: Value::Null, error },
        };
        let line = serde_json::to_string(&reply).unwrap_or_default();
        if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
            return 0;
        }
    }
}

/* ---------- window side ---------- */

struct Proc {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<Reply>,
}

/// A `shellmenu` backend that builds the menu in a helper. Started on the first right-click, again after a crash.
pub struct Host {
    spawn: fn() -> Command,
    proc: Option<Proc>,
}

pub fn host_menu() -> Box<dyn Backend> {
    Box::new(Host { spawn: helper, proc: None })
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(mut p) = self.proc.take() {
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
    }
}

impl Backend for Host {
    fn build(&mut self, paths: &[String], background: bool, hwnd: isize) -> Res<Vec<ShellItem>> {
        let v = self.call("menu", json!({ "paths": paths, "background": background, "hwnd": hwnd }), hwnd, Some(MENU_KILL))?;
        serde_json::from_value(v).map_err(|e| e.to_string())
    }
    fn invoke(&mut self, id: u32, hwnd: isize) -> Res<()> {
        if let Some(p) = &self.proc {
            allow_foreground(p.child.id()); // dialogs the item opens (Properties, Open with) may come to the front
        }
        // No time limit: an item can show a window for as long as the user likes. `shellmenu` stops waiting by itself.
        self.call("invoke", json!({ "id": id, "hwnd": hwnd }), hwnd, None).map(|_| ())
    }
    fn idle(&mut self) {}
}

impl Host {
    // No retry: sending a request that crashed the helper again would crash the next one too.
    fn call(&mut self, op: &str, args: Value, hwnd: isize, kill_after: Option<Duration>) -> Res<Value> {
        if self.proc.as_mut().is_some_and(|p| !matches!(p.child.try_wait(), Ok(None))) {
            self.proc = None; // it ended since the last call, for example in a Properties window
        }
        if self.proc.is_none() {
            self.proc = Some(start((self.spawn)())?);
        }
        let p = self.proc.as_mut().unwrap();
        let line = serde_json::to_string(&Request { op: op.into(), args }).map_err(|e| e.to_string())?;
        let mut alive = writeln!(p.stdin, "{line}").and_then(|_| p.stdin.flush()).is_ok();
        let start = Instant::now();
        while alive {
            match p.replies.recv_timeout(Duration::from_millis(100)) {
                Ok(r) if r.ok => return Ok(r.value),
                Ok(r) => return Err(r.error),
                Err(RecvTimeoutError::Disconnected) => alive = false,
                Err(RecvTimeoutError::Timeout) => {
                    alive = matches!(p.child.try_wait(), Ok(None));
                    if alive && kill_after.is_some_and(|d| start.elapsed() > d) {
                        let _ = p.child.kill();
                        alive = false;
                    }
                }
            }
        }
        let mut p = self.proc.take().unwrap();
        let _ = p.child.kill();
        let _ = p.child.wait();
        // A dialog the helper had open was owned by the window, which Windows turns off meanwhile.
        enable_window(hwnd);
        Err(if op == "invoke" { CRASHED_ACTION } else { CRASHED }.into())
    }
}

fn helper() -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap_or_else(|_| "files.exe".into()));
    cmd.arg("--menu-host");
    cmd
}

fn start(mut cmd: Command) -> Res<Proc> {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start the right-click menu helper: {e}"))?;
    let stdin = child.stdin.take().ok_or("Couldn't talk to the right-click menu helper.")?;
    let stdout = BufReader::new(child.stdout.take().ok_or("Couldn't talk to the right-click menu helper.")?);
    let (tx, replies) = channel();
    std::thread::spawn(move || {
        // Only real answers: an extension could write its own text to stdout.
        for line in stdout.lines() {
            let Ok(line) = line else { break };
            if let Ok(r) = serde_json::from_str::<Reply>(&line) {
                if tx.send(r).is_err() {
                    break;
                }
            }
        }
    });
    Ok(Proc { child, stdin, replies })
}

fn allow_foreground(pid: u32) {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
    }
}

fn enable_window(hwnd: isize) {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(windows::Win32::Foundation::HWND(hwnd as *mut std::ffi::c_void), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Stand-ins for the helper: one reads the request and dies, one reads it and never answers.
    fn crasher() -> Command {
        let mut c = Command::new("cmd");
        c.args(["/c", "set /p x= & exit 3"]);
        c
    }
    fn hanger() -> Command {
        let mut c = Command::new("cmd");
        c.args(["/c", "set /p x= & ping -n 30 127.0.0.1 >nul"]);
        c
    }

    #[test]
    fn a_crash_gives_a_message_and_a_new_helper_next_time() {
        let mut h = Host { spawn: crasher, proc: None };
        assert_eq!(h.build(&["a.txt".into()], false, 0).err().unwrap(), CRASHED);
        assert!(h.proc.is_none());
        assert_eq!(h.invoke(1, 0).unwrap_err(), CRASHED_ACTION);
    }

    #[test]
    fn a_hung_menu_is_ended() {
        let mut h = Host { spawn: hanger, proc: None };
        let t = Instant::now();
        assert_eq!(h.call("menu", json!({}), 0, Some(Duration::from_millis(500))).unwrap_err(), CRASHED);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        assert!(h.proc.is_none());
    }
}
