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
