//! Network: the shares on a server (`\\server` lists them like folders), and mapping a share to a drive letter.

/// `\\server` or `\\server\` (a server without a share): returns the server name.
pub fn server_of(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("\\\\")?.trim_end_matches('\\');
    (!rest.is_empty() && !rest.contains('\\') && !rest.starts_with('?') && !rest.starts_with('.')).then_some(rest)
}

pub struct Share {
    pub name: String,
    /// Admin shares like C$ and ADMIN$.
    pub special: bool,
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn message(code: u32) -> String {
    match code {
        5 => "Windows refused access. Open it in a tab with an identity that may use this server.".into(),
        53 | 67 | 2250 => "Windows can't find that server or share. Check the name, and that you're on the right network.".into(),
        85 => "That drive letter is already in use. Choose another.".into(),
        86 | 1326 => "The user name or password is wrong.".into(),
        1219 => "You're already connected to this server with another user name. Windows allows one per server: disconnect the other connection (or its drive) first.".into(),
        1202 => "That drive letter is remembered for another connection. Choose another letter.".into(),
        _ => std::io::Error::from_raw_os_error(code as i32).to_string(),
    }
}

/// The disk shares on `server` (printers and IPC$ are left out).
#[cfg(windows)]
pub fn shares(server: &str) -> Result<Vec<Share>, String> {
    use windows_sys::Win32::NetworkManagement::NetManagement::NetApiBufferFree;
    use windows_sys::Win32::Storage::FileSystem::{NetShareEnum, SHARE_INFO_1};
    const MAX_PREFERRED_LENGTH: u32 = u32::MAX;
    const STYPE_MASK: u32 = 0xFF;
    const STYPE_SPECIAL: u32 = 0x8000_0000;
    let srv = wide(&format!("\\\\{server}"));
    let mut buf: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total, mut resume) = (0u32, 0u32, 0u32);
    let rc = unsafe { NetShareEnum(srv.as_ptr(), 1, &mut buf, MAX_PREFERRED_LENGTH, &mut read, &mut total, &mut resume) };
    if rc != 0 && rc != 234 {
        return Err(message(rc));
    }
    let mut out = Vec::new();
    if !buf.is_null() {
        let items = unsafe { std::slice::from_raw_parts(buf as *const SHARE_INFO_1, read as usize) };
        for it in items {
            if it.shi1_type & STYPE_MASK != 0 {
                continue; // printer, device or IPC
            }
            let name = unsafe { pwstr(it.shi1_netname) };
            out.push(Share { special: it.shi1_type & STYPE_SPECIAL != 0 || name.ends_with('$'), name });
        }
        unsafe { NetApiBufferFree(buf as *const _) };
    }
    out.sort_by_key(|s| s.name.to_lowercase());
    Ok(out)
}

#[cfg(windows)]
unsafe fn pwstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

/// Drive letters that aren't used, from Z: down to D:.
#[cfg(windows)]
pub fn free_letters() -> Vec<String> {
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    (3..26u32).rev().filter(|i| mask & (1 << i) == 0).map(|i| format!("{}:", (b'A' + i as u8) as char)).collect()
}

/// Connects `letter` (like "Z:") to `remote` (`\\server\share`), as `user` when given, else as you.
/// `remember` reconnects it when you sign in.
#[cfg(windows)]
pub fn map_drive(letter: &str, remote: &str, user: Option<(String, String)>, remember: bool) -> Result<(), String> {
    use windows_sys::Win32::NetworkManagement::WNet::{WNetAddConnection2W, CONNECT_UPDATE_PROFILE, NETRESOURCEW, RESOURCETYPE_DISK};
    let mut local = wide(letter);
    let mut rem = wide(remote.trim_end_matches('\\'));
    let mut nr: NETRESOURCEW = unsafe { std::mem::zeroed() };
    nr.dwType = RESOURCETYPE_DISK;
    nr.lpLocalName = local.as_mut_ptr();
    nr.lpRemoteName = rem.as_mut_ptr();
    let (u, p) = match &user {
        Some((u, p)) => (Some(wide(u)), Some(wide(p))),
        None => (None, None),
    };
    let ptr = |v: &Option<Vec<u16>>| v.as_ref().map_or(std::ptr::null(), |w| w.as_ptr());
    let flags = if remember { CONNECT_UPDATE_PROFILE } else { 0 };
    match unsafe { WNetAddConnection2W(&nr, ptr(&p), ptr(&u), flags) } {
        0 => Ok(()),
        rc => Err(message(rc)),
    }
}

/// Disconnects a mapped drive (and forgets it for the next sign-in).
#[cfg(windows)]
pub fn unmap_drive(letter: &str) -> Result<(), String> {
    use windows_sys::Win32::NetworkManagement::WNet::{WNetCancelConnection2W, CONNECT_UPDATE_PROFILE};
    let l = wide(letter.trim_end_matches('\\'));
    match unsafe { WNetCancelConnection2W(l.as_ptr(), CONNECT_UPDATE_PROFILE, 1) } {
        0 => Ok(()),
        rc => Err(message(rc)),
    }
}

/// The `\\server\share` a mapped drive letter points to.
#[cfg(windows)]
pub fn remote_of(letter: &str) -> Option<String> {
    use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    let l = wide(letter.trim_end_matches('\\'));
    let mut buf = [0u16; 520];
    let mut n = buf.len() as u32;
    (unsafe { WNetGetConnectionW(l.as_ptr(), buf.as_mut_ptr(), &mut n) } == 0).then(|| unsafe { pwstr(buf.as_ptr()) })
}

/// The SMB server behind `path`: `\\server\...`, or a mapped network drive letter. None when it's local,
/// a `\\?\` / `\\.\` path, or WebDAV (`\\server@SSL\...`, `DavWWWRoot`), which doesn't use port 445.
fn smb_server_of(path: &str) -> Option<String> {
    let unc = if path.starts_with("\\\\") {
        path.to_string()
    } else {
        let letter = path.get(..2).filter(|l| l.ends_with(':'))?;
        if !is_remote_drive(letter) {
            return None;
        }
        remote_of(letter)?
    };
    let mut parts = unc.strip_prefix("\\\\")?.split(['\\', '/']);
    let server = parts.next().filter(|s| !s.is_empty() && *s != "?" && *s != ".")?;
    let webdav = server.contains('@') || parts.next().is_some_and(|s| s.eq_ignore_ascii_case("DavWWWRoot"));
    (!webdav).then(|| server.to_string())
}

#[cfg(windows)]
fn is_remote_drive(letter: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    unsafe { GetDriveTypeW(wide(&format!("{letter}\\")).as_ptr()) == DRIVE_REMOTE }
}
#[cfg(not(windows))]
fn is_remote_drive(_: &str) -> bool {
    false
}

/// Whether `server` answers on the SMB port within ~1.5 s. A refused connection still means it's on.
/// Name lookup errors count as reachable: let Windows report those itself.
fn probe(server: &str) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::{Duration, Instant};
    let budget = Duration::from_millis(1500);
    let start = Instant::now();
    let host = server.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    // Name resolution can hang too, so the whole probe runs on a thread we stop waiting for.
    std::thread::spawn(move || {
        let Ok(addrs) = (host.as_str(), 445).to_socket_addrs() else { return tx.send(true) };
        for a in addrs {
            let left = budget.saturating_sub(start.elapsed());
            if left.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(&a, left) {
                Ok(_) => return tx.send(true),
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return tx.send(true),
                Err(_) => {}
            }
        }
        tx.send(false)
    });
    rx.recv_timeout(budget + Duration::from_millis(100)).unwrap_or(false)
}

/// Fails fast with a friendly message when the network server behind `path` is offline,
/// instead of waiting 20+ s for Windows to give up. Answers are cached per server.
pub fn check_reachable(path: &str) -> Result<(), String> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<HashMap<String, (Instant, bool)>>> = Mutex::new(None);
    let Some(server) = smb_server_of(path) else { return Ok(()) };
    let key = server.to_lowercase();
    let fresh = |(at, ok): &(Instant, bool)| at.elapsed() < Duration::from_secs(if *ok { 30 } else { 3 });
    let cached = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key).filter(|e| fresh(e)).map(|e| e.1);
    let ok = cached.unwrap_or_else(|| {
        let ok = probe(&server);
        CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (Instant::now(), ok));
        ok
    });
    if ok { Ok(()) } else { Err(format!("\u{201c}{server}\u{201d} isn't answering. It may be turned off or not on this network.")) }
}

#[cfg(not(windows))]
pub fn shares(_: &str) -> Result<Vec<Share>, String> {
    Err("Network shares need Windows.".into())
}
#[cfg(not(windows))]
pub fn free_letters() -> Vec<String> {
    Vec::new()
}
#[cfg(not(windows))]
pub fn map_drive(_: &str, _: &str, _: Option<(String, String)>, _: bool) -> Result<(), String> {
    Err("Drive letters need Windows.".into())
}
#[cfg(not(windows))]
pub fn unmap_drive(_: &str) -> Result<(), String> {
    Err("Drive letters need Windows.".into())
}
#[cfg(not(windows))]
pub fn remote_of(_: &str) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::server_of;
    #[test]
    fn finds_server_paths() {
        assert_eq!(server_of(r"\\nas"), Some("nas"));
        assert_eq!(server_of(r"\\nas\"), Some("nas"));
        assert_eq!(server_of(r"\\nas\share"), None);
        assert_eq!(server_of(r"C:\x"), None);
        assert_eq!(server_of(r"\\?\C:"), None);
    }

    #[test]
    fn offline_server_fails_fast() {
        let t = std::time::Instant::now();
        assert!(super::check_reachable(r"\\192.0.2.1\share\x").is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(3), "took {:?}", t.elapsed());
        // Local paths and WebDAV are never probed.
        assert!(super::check_reachable(r"C:\Windows").is_ok());
        assert!(super::check_reachable(r"\\192.0.2.1@SSL\DavWWWRoot").is_ok());
    }

    #[test]
    fn localhost_is_reachable() {
        // Refused or accepted both mean the machine is on, so this holds without SMB running.
        assert!(super::check_reachable(r"\\localhost\C$").is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn lists_local_shares() {
        // Every Windows PC with file sharing has at least the admin shares; at worst this is an access error.
        match super::shares("localhost") {
            Ok(s) => assert!(s.iter().all(|x| !x.name.is_empty())),
            Err(e) => assert!(!e.is_empty()),
        }
    }
}
