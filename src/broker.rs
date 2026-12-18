//! One hidden helper process per saved identity: `files.exe --broker <id>`.
//!
//! The window starts the helper the way `runas /netonly` does (CreateProcessWithLogonW with
//! LOGON_NETCREDENTIALS_ONLY): local files stay yours, and everything the helper reaches over the network,
//! from any of its threads and from programs it starts (PowerShell, Robocopy, Git), goes as the identity.
//! A separate process keeps each identity's network sessions apart (Windows allows only one set of
//! credentials per server per logon session).
//!
//! Requests and answers are JSON lines over the helper's private stdin/stdout. Every request runs on its
//! own thread, so a long tool job doesn't hold up the file list. Events of tool jobs (progress, hits) come
//! back as `{"event", "payload"}` lines and are passed on to the window; `{"cancel": job}` stops a job.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};

type Res<T> = Result<T, String>;

/// One request and its reply, for the one-at-a-time protocol of the menu helper (`menuhost.rs`).
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Request {
    pub op: String,
    pub args: Value,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Reply {
    pub ok: bool,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub error: String,
}

/* ---------- helper process side ---------- */

pub fn serve(id: &str) -> i32 {
    let ready: Res<()> = crate::identity::find(id).map(|_| ()).ok_or_else(|| "This identity no longer exists.".to_string());
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let send = move |v: Value| {
        let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(o, "{v}").and_then(|_| o.flush());
    };
    let send = Arc::new(send);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                send(json!({"id": 0, "ok": false, "error": format!("Bad request: {e}")}));
                continue;
            }
        };
        if let Some(job) = req.get("cancel").and_then(Value::as_u64) {
            crate::cancel_tool(job);
            continue;
        }
        let (send, ready) = (send.clone(), ready.clone());
        std::thread::spawn(move || {
            let rid = req["id"].as_u64().unwrap_or(0);
            let op = req["op"].as_str().unwrap_or("");
            let events = send.clone();
            let emit: crate::tools::jobs::Emit = Arc::new(move |event, payload| events(json!({"event": event, "payload": payload})));
            let r = ready.and_then(|_| match crate::exec_op(op, &req["args"]) {
                Err(e) if e.starts_with("Unknown operation") => crate::exec_tool(op, &req["args"], &emit),
                r => r,
            });
            send(match r {
                Ok(value) => json!({"id": rid, "ok": true, "value": value}),
                Err(error) => json!({"id": rid, "ok": false, "error": error}),
            });
        });
    }
    0
}

/* ---------- window side ---------- */

type Pending = Arc<Mutex<HashMap<u64, Sender<Res<Value>>>>>;

struct Proc {
    #[cfg(windows)]
    process: std::os::windows::io::OwnedHandle,
    stdin: Mutex<File>,
    pending: Pending,
    alive: Arc<AtomicBool>,
}

impl Drop for Proc {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use std::os::windows::io::AsRawHandle;
            windows_sys::Win32::System::Threading::TerminateProcess(self.process.as_raw_handle(), 0);
        }
    }
}

impl Proc {
    fn send(&self, v: &Value) -> bool {
        let mut w = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        writeln!(w, "{v}").and_then(|_| w.flush()).is_ok()
    }
}

#[derive(Clone, Default)]
pub struct Brokers {
    procs: Arc<Mutex<HashMap<String, Arc<Proc>>>>,
    app: Arc<OnceLock<tauri::AppHandle>>,
    seq: Arc<AtomicU64>,
}

impl Brokers {
    /// Lets the helpers' events (tool progress, search hits) reach the window.
    pub fn set_app(&self, app: tauri::AppHandle) {
        let _ = self.app.set(app);
    }

    /// Stops the helper for `id` (after the identity was edited or removed).
    pub fn stop(&self, id: &str) {
        self.procs.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    /// Stops tool job `job` in whichever helper runs it.
    pub fn cancel(&self, job: u64) {
        let all: Vec<Arc<Proc>> = self.procs.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        all.iter().for_each(|p| {
            p.send(&json!({"cancel": job}));
        });
    }

    fn proc(&self, id: &str) -> Res<Arc<Proc>> {
        let mut map = self.procs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = map.get(id).filter(|p| p.alive.load(Ordering::Relaxed)) {
            return Ok(p.clone());
        }
        let p = Arc::new(spawn(id, self.app.get().cloned())?);
        map.insert(id.to_string(), p.clone());
        Ok(p)
    }

    /// Runs `op` as identity `id`. Blocking; call it from a worker thread.
    pub fn call(&self, id: &str, op: &str, args: Value) -> Res<Value> {
        if crate::identity::find(id).is_none() {
            return Err("This tab uses an identity that no longer exists. Pick another one.".into());
        }
        let rid = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let req = json!({"id": rid, "op": op, "args": args});
        // One retry with a fresh helper, in case the old one was closed or crashed.
        for _ in 0..2 {
            let p = self.proc(id)?;
            let (tx, rx) = channel();
            p.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(rid, tx);
            if p.send(&req) {
                return rx.recv().unwrap_or_else(|_| Err("The helper for this identity stopped. Try again.".into()));
            }
            p.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&rid);
            p.alive.store(false, Ordering::Relaxed);
        }
        Err("The helper for this identity stopped. Try again.".into())
    }
}

/// Reads the helper's answers and events until it ends, then fails whatever still waits.
fn read_answers(out: File, pending: Pending, alive: Arc<AtomicBool>, app: Option<tauri::AppHandle>) {
    for line in BufReader::new(out).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(event) = v["event"].as_str() {
            if let Some(app) = &app {
                use tauri::Emitter;
                let _ = app.emit(event, v["payload"].clone());
            }
            continue;
        }
        let Some(tx) = v["id"].as_u64().and_then(|id| pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)) else { continue };
        let _ = tx.send(if v["ok"].as_bool() == Some(true) {
            Ok(v["value"].clone())
        } else {
            Err(v["error"].as_str().unwrap_or("The identity helper sent a bad answer.").to_string())
        });
    }
    alive.store(false, Ordering::Relaxed);
    pending.lock().unwrap_or_else(|e| e.into_inner()).clear(); // dropping the senders wakes the callers
}

#[cfg(windows)]
fn spawn(id: &str, app: Option<tauri::AppHandle>) -> Res<Proc> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{CloseHandle, SetHandleInformation, HANDLE_FLAG_INHERIT};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessWithLogonW, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, LOGON_NETCREDENTIALS_ONLY, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES,
        STARTUPINFOW,
    };
    let ident = crate::identity::find(id).ok_or("This identity no longer exists.")?;
    let (user, mut password) = crate::identity::vault::read(&crate::identity::target(id))?;
    let who = if user.is_empty() { ident.qualified() } else { user };
    let (user, domain) = crate::identity::netonly_parts(&who);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_string_lossy().to_string();
    let mut cmd = crate::wide(&format!("\"{exe}\" --broker {id}"));
    // Your own environment, so the helper finds Files's data where the window does.
    let mut env: Vec<u16> = std::env::vars_os().flat_map(|(k, v)| {
        let mut kv = k;
        kv.push("=");
        kv.push(v);
        std::os::windows::ffi::OsStrExt::encode_wide(kv.as_os_str()).chain(Some(0)).collect::<Vec<_>>()
    }).collect();
    env.push(0);
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: 1 };
    let (mut in_r, mut in_w, mut out_r, mut out_w) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    unsafe {
        if CreatePipe(&mut in_r, &mut in_w, &sa, 0) == 0 || CreatePipe(&mut out_r, &mut out_w, &sa, 0) == 0 {
            return Err(format!("Couldn't start the helper for this identity: {}", std::io::Error::last_os_error()));
        }
        // Only the helper's ends are passed on.
        SetHandleInformation(in_w, HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(out_r, HANDLE_FLAG_INHERIT, 0);
    }
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
    si.hStdInput = in_r;
    si.hStdOutput = out_w;
    let (u, d, app_w) = (crate::wide(&user), crate::wide(&domain), crate::wide(&exe));
    let mut p = crate::wide(&password);
    zeroize::Zeroize::zeroize(&mut password);
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        CreateProcessWithLogonW(
            u.as_ptr(),
            if domain.is_empty() { std::ptr::null() } else { d.as_ptr() },
            p.as_ptr(),
            LOGON_NETCREDENTIALS_ONLY,
            app_w.as_ptr(),
            cmd.as_mut_ptr(),
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr() as *const _,
            std::ptr::null(),
            &si,
            &mut pi,
        )
    } != 0;
    let e = std::io::Error::last_os_error();
    zeroize::Zeroize::zeroize(&mut p);
    unsafe {
        CloseHandle(in_r);
        CloseHandle(out_w);
    }
    if !ok {
        unsafe {
            CloseHandle(in_w);
            CloseHandle(out_r);
        }
        return Err(match e.raw_os_error() {
            Some(1058) => "Windows' Secondary Logon service is turned off, so Files can't use saved identities.".into(),
            _ => format!("Couldn't start the helper for {who}: {e}"),
        });
    }
    unsafe { CloseHandle(pi.hThread) };
    let (stdin, stdout) = unsafe { (File::from_raw_handle(in_w), File::from_raw_handle(out_r)) };
    let pending: Pending = Default::default();
    let alive = Arc::new(AtomicBool::new(true));
    let (p2, a2) = (pending.clone(), alive.clone());
    std::thread::spawn(move || read_answers(stdout, p2, a2, app));
    Ok(Proc { process: unsafe { OwnedHandle::from_raw_handle(pi.hProcess) }, stdin: Mutex::new(stdin), pending, alive })
}

#[cfg(not(windows))]
fn spawn(_: &str, _: Option<tauri::AppHandle>) -> Res<Proc> {
    Err("Saved identities need Windows.".into())
}
