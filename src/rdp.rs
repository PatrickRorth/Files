//! Remote desktop in a tab.
//!
//! Connections (name, address, folder, which credentials) are kept in `rdp.json` next to `identities.json`. A password
//! saved for one connection lives in Windows Credential Manager under `Files/Rdp/<id>`; a connection can also use one
//! of the saved identities, or ask every time.
//!
//! The remote desktop itself is Windows' own RDP control (mstscax.dll, the engine of Remote Desktop Connection). It runs
//! in a helper process, `files.exe --rdp-host`, one per open connection, in a window owned by the Files window and
//! placed over the tab (a child window would be drawn over by WebView2). So a crash in the control ends only that connection, and passwords are read by the helper, never by
//! the window. One JSON request per line on the helper's stdin, one event per line on its stdout.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

type Res<T> = Result<T, String>;

/* ---------- saved connections ---------- */

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    /// Folder in the list, "" for none. Folders are just this text; renaming one renames it on every connection.
    pub folder: String,
    /// "ask" (Windows asks when connecting), "identity" (one of the saved identities) or "saved" (a password kept for this connection).
    pub cred: String,
    pub identity: String,
    pub user: String,
    pub domain: String,
    pub clipboard: bool,
    pub drives: bool,
    pub starred: bool,
}

pub fn target(id: &str) -> String {
    format!("Files/Rdp/{id}")
}

/// FILES_TEST_RDP_FILE replaces the file, so tests never touch the real list.
fn store_path() -> PathBuf {
    match std::env::var("FILES_TEST_RDP_FILE") {
        Ok(f) if !f.is_empty() => PathBuf::from(f),
        _ => crate::install::data_dir().join("rdp.json"),
    }
}

pub fn list() -> Vec<Connection> {
    fs::read_to_string(store_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_all(all: &[Connection]) -> Res<()> {
    let path = store_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Couldn't save the connections: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(all).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| format!("Couldn't save the connections: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("Couldn't save the connections: {e}"))
}

fn new_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("r{:x}", n)
}

/// Splits "host", "host:3390" or "[::1]:3390" into host and the port, if one is given.
fn host_port(s: &str) -> Res<(String, Option<u16>)> {
    let s = s.trim();
    if s.is_empty() {
        return Err("Type the computer's name or address.".into());
    }
    if let Some(rest) = s.strip_prefix('[') {
        let (h, tail) = rest.split_once(']').ok_or("Close the [ ] around the address.")?;
        let port = match tail.strip_prefix(':') {
            Some(p) => Some(p.parse().map_err(|_| "The port after : must be a number.")?),
            None => None,
        };
        return Ok((h.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Ok((h.to_string(), Some(p.parse().map_err(|_| "The port after : must be a number.")?))),
        _ => Ok((s.to_string(), None)),
    }
}

/// Adds (empty id) or updates a connection. A password is saved only for cred "saved"; empty keeps the saved one.
pub fn save(mut c: Connection, password: Option<String>) -> Res<Connection> {
    c.name = c.name.trim().to_string();
    let (host, port) = host_port(&c.host)?;
    c.host = host;
    // A port in the address ("host:3390") wins over the port field.
    c.port = port.unwrap_or(if c.port == 0 { 3389 } else { c.port });
    if c.name.is_empty() {
        c.name = c.host.clone();
    }
    c.folder = c.folder.trim().to_string();
    c.user = c.user.trim().to_string();
    c.domain = c.domain.trim().to_string();
    if c.user.contains('\\') && c.domain.is_empty() {
        let (d, u) = c.user.split_once('\\').map(|(d, u)| (d.to_string(), u.to_string())).unwrap_or_default();
        c.domain = d;
        c.user = u;
    }
    if !["ask", "identity", "saved"].contains(&c.cred.as_str()) {
        c.cred = "ask".into();
    }
    if c.cred == "identity" && crate::identity::find(&c.identity).is_none() {
        return Err("Pick one of the saved identities.".into());
    }
    let mut all = list();
    let existing = all.iter().position(|x| !c.id.is_empty() && x.id == c.id);
    if !c.id.is_empty() && existing.is_none() {
        return Err("This connection no longer exists.".into());
    }
    if c.id.is_empty() {
        c.id = new_id();
    }
    let password = password.filter(|p| !p.is_empty());
    #[cfg(windows)]
    {
        if c.cred == "saved" {
            if c.user.is_empty() {
                return Err("Type the user name to save a password for.".into());
            }
            let who = if c.domain.is_empty() { c.user.clone() } else { format!("{}\\{}", c.domain, c.user) };
            match password {
                Some(mut p) => {
                    let r = crate::identity::vault::write(&target(&c.id), &who, &p);
                    p.clear();
                    r?;
                }
                None => {
                    let (_, mut p) = crate::identity::vault::read(&target(&c.id)).map_err(|_| "Type the password to save.".to_string())?;
                    let r = crate::identity::vault::write(&target(&c.id), &who, &p);
                    p.clear();
                    r?;
                }
            }
        } else {
            crate::identity::vault::delete(&target(&c.id))?;
        }
    }
    match existing {
        Some(i) => all[i] = c.clone(),
        None => all.push(c.clone()),
    }
    save_all(&all)?;
    Ok(c)
}

pub fn remove(id: &str) -> Res<()> {
    let mut all = list();
    all.retain(|c| c.id != id);
    save_all(&all)?;
    #[cfg(windows)]
    crate::identity::vault::delete(&target(id))?;
    Ok(())
}

/// Renames a folder on every connection in it ("" takes them out of folders).
pub fn rename_folder(from: &str, to: &str) -> Res<()> {
    let mut all = list();
    all.iter_mut().filter(|c| c.folder == from).for_each(|c| c.folder = to.trim().to_string());
    save_all(&all)
}

/// A removed identity leaves its connections asking for credentials instead of pointing at nothing.
pub fn forget_identity(id: &str) {
    let mut all = list();
    let mut changed = false;
    for c in all.iter_mut().filter(|c| c.cred == "identity" && c.identity == id) {
        c.cred = "ask".into();
        c.identity.clear();
        changed = true;
    }
    if changed {
        let _ = save_all(&all);
    }
}

/* ---------- window side: one helper per open connection ---------- */

struct Session {
    child: Child,
    stdin: ChildStdin,
}

#[derive(Default, Clone)]
pub struct Sessions(Arc<Mutex<HashMap<String, Session>>>);

#[derive(Deserialize, Clone, Copy, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Sessions {
    /// Starts the helper for tab `key` with connection `id`. Events come to the window as `rdp-event` {key, ...}.
    pub fn open(&self, app: tauri::AppHandle, parent: isize, key: &str, id: &str, r: Rect, visible: bool) -> Res<()> {
        use tauri::Emitter;
        let c = list().into_iter().find(|c| c.id == id).ok_or("This connection no longer exists.")?;
        self.close(key);
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(exe);
        cmd.arg("--rdp-host").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().map_err(|e| format!("Couldn't start the remote desktop: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("Couldn't start the remote desktop.")?;
        let stdout = child.stdout.take().ok_or("Couldn't start the remote desktop.")?;
        let start = json!({"op":"start", "parent":parent, "x":r.x, "y":r.y, "w":r.w, "h":r.h, "visible":visible, "conn":c});
        writeln!(stdin, "{start}").map_err(|e| format!("Couldn't start the remote desktop: {e}"))?;
        let k = key.to_string();
        let sessions = self.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(mut v) = serde_json::from_str::<Value>(&line) {
                    v["key"] = json!(k);
                    let _ = app.emit("rdp-event", v);
                }
            }
            // The helper is gone (closed, or the control crashed).
            sessions.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&k);
            let _ = app.emit("rdp-event", json!({"key":k, "ev":"gone"}));
        });
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(key.to_string(), Session { child, stdin });
        Ok(())
    }

    fn send(&self, key: &str, v: Value) -> Res<()> {
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let s = all.get_mut(key).ok_or("This remote desktop isn't open.")?;
        writeln!(s.stdin, "{v}").map_err(|_| "This remote desktop isn't open.".to_string())
    }

    pub fn place(&self, key: &str, r: Rect, visible: bool) -> Res<()> {
        self.send(key, json!({"op":"place", "x":r.x, "y":r.y, "w":r.w, "h":r.h, "visible":visible}))
    }

    pub fn disconnect(&self, key: &str) -> Res<()> {
        self.send(key, json!({"op":"disconnect"}))
    }

    pub fn focus(&self, key: &str) -> Res<()> {
        self.send(key, json!({"op":"focus"}))
    }

    /// Ends the helper. Its window goes with it.
    pub fn close(&self, key: &str) {
        if let Some(mut s) = self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(key) {
            let _ = writeln!(s.stdin, "{}", json!({"op":"quit"}));
            let _ = s.child.kill();
            let _ = s.child.wait();
        }
    }
}

/* ---------- helper process side ---------- */

#[cfg(windows)]
pub fn serve() -> i32 {
    host::serve()
}

#[cfg(windows)]
mod host {
    use super::Connection;
    use serde_json::{json, Value};
    use std::io::{BufRead, Write};
    use std::mem::ManuallyDrop;
    use std::sync::mpsc::{channel, TryRecvError};
    use std::sync::{Arc, Mutex};
    use windows::core::{implement, interface, IUnknown, Interface, BSTR, GUID, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{HWND, POINT, VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Com::{
        CoInitializeEx, IConnectionPointContainer, IDispatch, IDispatch_Impl, IDispatch_Vtbl, ITypeInfo, COINIT_APARTMENTTHREADED, DISPATCH_FLAGS, DISPATCH_METHOD,
        DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Variant::{VariantClear, VARENUM, VARIANT, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_I2, VT_I4, VT_UI4};
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetWindow, MsgWaitForMultipleObjectsEx, PeekMessageW, SetWindowPos, ShowWindow, TranslateMessage,
        GW_CHILD, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNA, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW,
        WS_POPUP,
    };

    /// MsRdpClient10NotSafeForScripting ("redistributable" version 11): the one that takes a password from its container.
    const CLSID: &str = "{C0EFA91A-EEB7-41C7-97FA-F0ED645EFB24}";
    const LOCALE: u32 = 0x0400;
    const IID_NONSCRIPTABLE3: GUID = GUID::from_u128(0xb3378d90_0728_45c7_8ed7_b6159fb92219);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn step(s: &str) {
        eprintln!("rdp: {s}");
    }

    fn say(v: Value) {
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{v}");
        let _ = o.flush();
    }

    /* A VARIANT that frees what it holds. */
    struct Var(VARIANT);
    impl Drop for Var {
        fn drop(&mut self) {
            unsafe {
                let _ = VariantClear(&mut self.0);
            }
        }
    }
    impl Var {
        fn of(t: VARENUM, set: impl FnOnce(&mut windows::Win32::System::Variant::VARIANT_0_0_0)) -> Var {
            let mut v = VARIANT::default();
            unsafe {
                (*v.Anonymous.Anonymous).vt = t;
                set(&mut (*v.Anonymous.Anonymous).Anonymous);
            }
            Var(v)
        }
        fn s(s: &str) -> Var {
            Var::of(VT_BSTR, |a| a.bstrVal = ManuallyDrop::new(BSTR::from(s)))
        }
        fn b(b: bool) -> Var {
            Var::of(VT_BOOL, |a| a.boolVal = if b { VARIANT_TRUE } else { VARIANT_FALSE })
        }
        fn i(i: i32) -> Var {
            Var::of(VT_I4, |a| a.lVal = i)
        }
        fn u(u: u32) -> Var {
            Var::of(VT_UI4, |a| a.ulVal = u)
        }
        fn vt(&self) -> VARENUM {
            unsafe { self.0.Anonymous.Anonymous.vt }
        }
        fn int(&self) -> i32 {
            unsafe {
                match self.vt() {
                    VT_I4 | VT_UI4 => self.0.Anonymous.Anonymous.Anonymous.lVal,
                    VT_I2 => self.0.Anonymous.Anonymous.Anonymous.iVal as i32,
                    VT_BOOL => (self.0.Anonymous.Anonymous.Anonymous.boolVal != VARIANT_FALSE) as i32,
                    _ => 0,
                }
            }
        }
        fn text(&self) -> String {
            if self.vt() == VT_BSTR {
                unsafe { self.0.Anonymous.Anonymous.Anonymous.bstrVal.to_string() }
            } else {
                String::new()
            }
        }
        fn disp(&self) -> Option<IDispatch> {
            if self.vt() == VT_DISPATCH {
                unsafe { (*self.0.Anonymous.Anonymous.Anonymous.pdispVal).clone() }
            } else {
                None
            }
        }
    }

    /* Late-bound calls on the control, by name, so no vtables have to be written out by hand. */
    struct Disp(IDispatch);
    impl Disp {
        fn id(&self, name: &str) -> windows::core::Result<i32> {
            let n = wide(name);
            let p = PCWSTR(n.as_ptr());
            let mut id = 0;
            unsafe { self.0.GetIDsOfNames(&GUID::zeroed(), &p, 1, LOCALE, &mut id)? };
            Ok(id)
        }
        fn invoke(&self, name: &str, flags: DISPATCH_FLAGS, mut args: Vec<Var>) -> windows::core::Result<Var> {
            let id = self.id(name)?;
            args.reverse(); // DISPPARAMS takes them last first
            let mut raw: Vec<VARIANT> = args.iter().map(|a| unsafe { std::ptr::read(&a.0) }).collect();
            let mut put = -3i32; // DISPID_PROPERTYPUT
            let params = DISPPARAMS {
                rgvarg: if raw.is_empty() { std::ptr::null_mut() } else { raw.as_mut_ptr() },
                rgdispidNamedArgs: if flags == DISPATCH_PROPERTYPUT { &mut put } else { std::ptr::null_mut() },
                cArgs: raw.len() as u32,
                cNamedArgs: (flags == DISPATCH_PROPERTYPUT) as u32,
            };
            let mut out = Var(VARIANT::default());
            let r = unsafe { self.0.Invoke(id, &GUID::zeroed(), LOCALE, flags, &params, Some(&mut out.0), None, None) };
            std::mem::forget(raw); // still owned by `args`, which frees them
            r.map(|_| out)
        }
        fn put(&self, name: &str, v: Var) -> windows::core::Result<()> {
            self.invoke(name, DISPATCH_PROPERTYPUT, vec![v]).map(|_| ())
        }
        fn get(&self, name: &str) -> windows::core::Result<Var> {
            self.invoke(name, DISPATCH_PROPERTYGET, vec![])
        }
        fn call(&self, name: &str, args: Vec<Var>) -> windows::core::Result<Var> {
            self.invoke(name, DISPATCH_METHOD, args)
        }
        fn sub(&self, name: &str) -> windows::core::Result<Disp> {
            self.get(name)?.disp().map(Disp).ok_or_else(|| windows::core::Error::from(HRESULT(0x80004002u32 as i32)))
        }
    }

    /* Events of the control (IMsTscAxEvents). Only the numbers that matter are kept; the loop handles them. */
    #[interface("336d5562-efa8-482e-8cb3-c5c0fc7a7db6")]
    unsafe trait IMsTscAxEvents: IDispatch {}

    #[implement(IMsTscAxEvents)]
    struct Sink {
        events: Arc<Mutex<Vec<(i32, i32)>>>,
    }
    impl IMsTscAxEvents_Impl for Sink_Impl {}
    impl IDispatch_Impl for Sink_Impl {
        fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
            Ok(0)
        }
        fn GetTypeInfo(&self, _: u32, _: u32) -> windows::core::Result<ITypeInfo> {
            Err(windows::core::Error::from(HRESULT(0x80004001u32 as i32)))
        }
        fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> windows::core::Result<()> {
            Err(windows::core::Error::from(HRESULT(0x80004001u32 as i32)))
        }
        fn Invoke(&self, id: i32, _: *const GUID, _: u32, _: DISPATCH_FLAGS, p: *const DISPPARAMS, _: *mut VARIANT, _: *mut EXCEPINFO, _: *mut u32) -> windows::core::Result<()> {
            let arg = unsafe {
                if !p.is_null() && (*p).cArgs >= 1 && !(*p).rgvarg.is_null() {
                    // The last argument comes first; every event used here has one number.
                    let v = &*(*p).rgvarg.add((*p).cArgs as usize - 1);
                    match v.Anonymous.Anonymous.vt {
                        VT_I4 | VT_UI4 => v.Anonymous.Anonymous.Anonymous.lVal,
                        VT_I2 => v.Anonymous.Anonymous.Anonymous.iVal as i32,
                        _ => 0,
                    }
                } else {
                    0
                }
            };
            self.events.lock().unwrap_or_else(|e| e.into_inner()).push((id, arg));
            Ok(())
        }
    }

    type AxInit = unsafe extern "system" fn() -> i32;
    type AxGetControl = unsafe extern "system" fn(HWND, *mut *mut core::ffi::c_void) -> HRESULT;

    struct Rdp {
        win: HWND,
        owner: HWND,
        ctl: Disp,
        _sink: IDispatch,
        events: Arc<Mutex<Vec<(i32, i32)>>>,
        size: (i32, i32),
        logged_in: bool,
        /// Where it goes in the Files window (client pixels), and where it went on the screen.
        at: (i32, i32, i32, i32),
        shown: (i32, i32),
    }

    /// Screen position of a point in the Files window.
    fn screen(owner: HWND, x: i32, y: i32) -> (i32, i32) {
        let mut p = POINT { x, y };
        unsafe {
            let _ = ClientToScreen(owner, &mut p);
        }
        (p.x, p.y)
    }

    // The remote screen is a window of its own, owned by the Files window: always above it (a child window would be
    // drawn over by WebView2), hidden with it when it's minimized, and moved along with it (see `follow`).
    fn place(r: &mut Rdp, v: &Value) {
        let g = |k: &str| v[k].as_i64().unwrap_or(0) as i32;
        r.at = (g("x"), g("y"), g("w").max(1), g("h").max(1));
        r.shown = screen(r.owner, r.at.0, r.at.1);
        unsafe {
            let _ = SetWindowPos(r.win, None, r.shown.0, r.shown.1, r.at.2, r.at.3, SWP_NOACTIVATE | SWP_NOZORDER);
            let _ = ShowWindow(r.win, if v["visible"].as_bool().unwrap_or(true) { SW_SHOWNA } else { SW_HIDE });
        }
    }

    /// Keeps the remote screen over the tab while the Files window is moved.
    fn follow(r: &mut Rdp) {
        let p = screen(r.owner, r.at.0, r.at.1);
        if p != r.shown {
            r.shown = p;
            unsafe {
                let _ = SetWindowPos(r.win, None, p.0, p.1, 0, 0, SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE);
            }
        }
    }

    /// What the remote desktop did, in rdp-log.txt next to Files's settings, to find out why a connection dropped.
    fn log(s: &str) {
        let f = crate::install::data_dir().join("rdp-log.txt");
        if std::fs::metadata(&f).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
            let _ = std::fs::rename(&f, f.with_extension("old.txt"));
        }
        if let Ok(mut o) = std::fs::OpenOptions::new().create(true).append(true).open(&f) {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let _ = writeln!(o, "{t} {s}");
        }
    }

    // Remote desktops want an even width; the size has to stay within what RDP allows.
    fn desk(w: i32, h: i32) -> (i32, i32) {
        ((w.clamp(200, 8192) / 2) * 2, h.clamp(200, 8192))
    }

    fn start(v: &Value) -> Result<Rdp, String> {
        let c: Connection = serde_json::from_value(v["conn"].clone()).map_err(|e| e.to_string())?;
        let owner = HWND(v["parent"].as_i64().unwrap_or(0) as isize as *mut core::ffi::c_void);
        let g = |k: &str| v[k].as_i64().unwrap_or(0) as i32;
        let (sx, sy) = screen(owner, g("x"), g("y"));
        log(&format!("connect {}:{} as {}", c.host, c.port, c.cred));
        unsafe {
            let atl = LoadLibraryW(windows::core::w!("atl.dll")).map_err(|e| format!("Windows' ActiveX host (atl.dll) is missing: {e}"))?;
            let init: AxInit = std::mem::transmute(GetProcAddress(atl, windows::core::s!("AtlAxWinInit")).ok_or("atl.dll has no AtlAxWinInit")?);
            let get: AxGetControl = std::mem::transmute(GetProcAddress(atl, windows::core::s!("AtlAxGetControl")).ok_or("atl.dll has no AtlAxGetControl")?);
            step("atl init");
            init();
            let clsid = wide(CLSID);
            let win = CreateWindowExW(
                WS_EX_TOOLWINDOW, // not in the taskbar or Alt+Tab: it's part of the Files window
                windows::core::w!("AtlAxWin"),
                PCWSTR(clsid.as_ptr()),
                WS_POPUP | WS_CLIPCHILDREN,
                sx,
                sy,
                g("w").max(1),
                g("h").max(1),
                Some(owner),
                None,
                None,
                None,
            )
            .map_err(|e| format!("Couldn't make the remote desktop window: {e}"))?;
            step("window made");
            let mut unk: *mut core::ffi::c_void = std::ptr::null_mut();
            get(win, &mut unk).ok().map_err(|e| format!("Windows' remote desktop control didn't start: {e}"))?;
            if unk.is_null() {
                let _ = DestroyWindow(win);
                return Err("Windows' remote desktop control isn't installed.".into());
            }
            step("got control");
            let unk = IUnknown::from_raw(unk);
            let ctl = Disp(unk.cast::<IDispatch>().map_err(|e| e.to_string())?);
            let set = |d: &Disp, k: &str, val: Var| d.put(k, val).map_err(|e| format!("Couldn't set {k}: {e}"));
            set(&ctl, "Server", Var::s(&c.host))?;
            let (dw, dh) = desk(g("w"), g("h"));
            set(&ctl, "DesktopWidth", Var::i(dw))?;
            set(&ctl, "DesktopHeight", Var::i(dh))?;
            step("size set");
            let adv = ctl.sub("AdvancedSettings9").map_err(|e| format!("This Windows' remote desktop control is too old: {e}"))?;
            set(&adv, "RDPPort", Var::i(c.port as i32))?;
            set(&adv, "EnableCredSspSupport", Var::b(true))?;
            // 2: warn about a certificate that can't be checked, and let the person decide (as Remote Desktop Connection does).
            set(&adv, "AuthenticationLevel", Var::i(2))?;
            set(&adv, "RedirectClipboard", Var::b(c.clipboard))?;
            set(&adv, "RedirectDrives", Var::b(c.drives))?;
            set(&adv, "EnableAutoReconnect", Var::b(true))?;
            set(&adv, "GrabFocusOnConnect", Var::b(true))?;
            // Windows-key combinations go to the remote computer while it has the keyboard.
            let _ = ctl.sub("SecuredSettings3").and_then(|s| s.put("KeyboardHookMode", Var::i(1)));
            step("settings set");
            let mut password: Option<String> = None;
            let (mut user, mut domain) = (c.user.clone(), c.domain.clone());
            match c.cred.as_str() {
                "identity" => {
                    let id = crate::identity::find(&c.identity).ok_or("The saved identity for this connection is gone. Edit the connection and pick one.")?;
                    let (_, p) = crate::identity::vault::read(&crate::identity::target(&id.id))?;
                    user = id.user.clone();
                    domain = id.domain.clone();
                    password = Some(p);
                }
                "saved" => {
                    let (_, p) = crate::identity::vault::read(&super::target(&c.id)).map_err(|_| "The saved password for this connection is gone. Edit the connection and type it again.".to_string())?;
                    password = Some(p);
                }
                _ => {}
            }
            if !user.is_empty() {
                set(&ctl, "UserName", Var::s(&user))?;
            }
            if !domain.is_empty() {
                set(&ctl, "Domain", Var::s(&domain))?;
            }
            match password {
                Some(mut p) => {
                    let r = set(&adv, "ClearTextPassword", Var::s(&p));
                    p.clear();
                    r?;
                }
                None => {
                    // No password: Windows asks, in its own credentials window.
                    let ns = unk.query_iid(IID_NONSCRIPTABLE3);
                    if let Some(ns) = ns {
                        type PutBool = unsafe extern "system" fn(*mut core::ffi::c_void, VARIANT_BOOL) -> HRESULT;
                        let vt = *(ns as *const *const usize);
                        let f: PutBool = std::mem::transmute(*vt.add(19)); // IMsRdpClientNonScriptable3::put_PromptForCredentials
                        let _ = f(ns, VARIANT_TRUE);
                        let rel: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 = std::mem::transmute(*vt.add(2));
                        rel(ns);
                    }
                }
            }
            step("credentials set");
            let events = Arc::new(Mutex::new(Vec::new()));
            let ev: IMsTscAxEvents = Sink { events: events.clone() }.into();
            let sink: IDispatch = ev.cast().map_err(|e| e.to_string())?;
            let cpc = unk.cast::<IConnectionPointContainer>().map_err(|e| e.to_string())?;
            let cp = cpc.FindConnectionPoint(&GUID::from_u128(0x336d5562_efa8_482e_8cb3_c5c0fc7a7db6)).map_err(|e| e.to_string())?;
            cp.Advise(&sink).map_err(|e| format!("Couldn't follow the connection: {e}"))?;
            step("advised");
            let mut r = Rdp { win, owner, ctl, _sink: sink, events, size: (dw, dh), logged_in: false, at: (0, 0, 0, 0), shown: (0, 0) };
            place(&mut r, v);
            r.ctl.call("Connect", vec![]).map_err(|e| format!("Couldn't connect: {e}"))?;
            say(json!({"ev":"state", "state":"connecting"}));
            Ok(r)
        }
    }

    trait QueryIid {
        unsafe fn query_iid(&self, iid: GUID) -> Option<*mut core::ffi::c_void>;
    }
    impl QueryIid for IUnknown {
        unsafe fn query_iid(&self, iid: GUID) -> Option<*mut core::ffi::c_void> {
            let mut p = std::ptr::null_mut();
            (Interface::vtable(self).QueryInterface)(Interface::as_raw(self), &iid, &mut p).ok().ok().map(|_| p).filter(|p| !p.is_null())
        }
    }

    impl Rdp {
        fn pump_events(&mut self) -> bool {
            let evs: Vec<(i32, i32)> = std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()));
            for (id, arg) in evs {
                log(&format!("event {id} {arg}"));
                match id {
                    2 => say(json!({"ev":"state", "state":"connected"})),
                    3 => {
                        self.logged_in = true;
                        say(json!({"ev":"state", "state":"loggedin"}))
                    }
                    4 => {
                        let ext = self.ctl.get("ExtendedDisconnectReason").map(|v| v.int()).unwrap_or(0);
                        let text = self.ctl.call("GetErrorDescription", vec![Var::u(arg as u32), Var::u(ext as u32)]).map(|v| v.text()).unwrap_or_default();
                        // 1, 2 and 3: closed from this side or signed out there. Anything else is a problem worth showing.
                        let normal = [1, 2, 3].contains(&arg);
                        log(&format!("disconnected {arg} ext {ext}: {text}"));
                        say(json!({"ev":"state", "state":"disconnected", "reason":arg, "ext":ext, "text":text, "normal":normal}));
                    }
                    10 => say(json!({"ev":"error", "text":format!("The remote desktop stopped with error {arg}.")})),
                    17 => say(json!({"ev":"state", "state":"reconnecting"})),
                    33 => say(json!({"ev":"state", "state":"loggedin"})),
                    _ => {}
                }
            }
            true
        }

        fn resize(&mut self, w: i32, h: i32) {
            let (dw, dh) = desk(w, h);
            if (dw, dh) == self.size || !self.logged_in {
                return;
            }
            self.size = (dw, dh);
            // Asks the remote computer to change its screen to the tab's size (Windows 8.1 / Server 2012 R2 and later).
            let _ = self.ctl.call("UpdateSessionDisplaySettings", vec![Var::u(dw as u32), Var::u(dh as u32), Var::u(0), Var::u(0), Var::u(0), Var::u(100), Var::u(100)]);
        }
    }

    pub fn serve() -> i32 {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let (tx, rx) = channel::<String>();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
            // The window closed its end: Files quit or the tab closed.
            std::process::exit(0);
        });
        let mut rdp: Option<Rdp> = None;
        loop {
            unsafe {
                MsgWaitForMultipleObjectsEx(None, 30, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if let Some(r) = rdp.as_mut() {
                r.pump_events();
                follow(r);
            }
            loop {
                let line = match rx.try_recv() {
                    Ok(l) => l,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return 0,
                };
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                match v["op"].as_str().unwrap_or("") {
                    "start" => match start(&v) {
                        Ok(r) => rdp = Some(r),
                        Err(e) => {
                            log(&format!("error: {e}"));
                            say(json!({"ev":"error", "text":e}))
                        }
                    },
                    "place" => {
                        if let Some(r) = rdp.as_mut() {
                            place(r, &v);
                            r.resize(v["w"].as_i64().unwrap_or(0) as i32, v["h"].as_i64().unwrap_or(0) as i32);
                        }
                    }
                    "focus" => {
                        if let Some(r) = rdp.as_ref() {
                            unsafe {
                                let inner = GetWindow(r.win, GW_CHILD).unwrap_or(r.win);
                                let _ = SetFocus(Some(inner));
                            }
                        }
                    }
                    "disconnect" => {
                        if let Some(r) = rdp.as_ref() {
                            let _ = r.ctl.call("Disconnect", vec![]);
                        }
                    }
                    "quit" => return 0,
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_ports() {
        assert_eq!(host_port("server1").unwrap(), ("server1".into(), None));
        assert_eq!(host_port(" srv.contoso.local:3390 ").unwrap(), ("srv.contoso.local".into(), Some(3390)));
        assert_eq!(host_port("[fe80::1]:4000").unwrap(), ("fe80::1".into(), Some(4000)));
        assert_eq!(host_port("fe80::1").unwrap(), ("fe80::1".into(), None));
        assert!(host_port("").is_err());
        assert!(host_port("srv:abc").is_err());
    }
}
