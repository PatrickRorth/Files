//! Saved Windows identities (for example DOMAIN\admin for a network share).
//!
//! Only the name, domain, user name and color are kept in `identities.json`. The password lives in
//! Windows Credential Manager under `Files/Identities/<id>` and is read only by the broker process
//! that acts as that identity (see `broker.rs`), never by the window itself.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

type Res<T> = Result<T, String>;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub id: String,
    pub name: String,
    pub domain: String,
    pub user: String,
    pub color: String,
}

impl Identity {
    /// `DOMAIN\user`, or just `user` when no domain is given.
    pub fn qualified(&self) -> String {
        if self.domain.trim().is_empty() {
            self.user.clone()
        } else {
            format!("{}\\{}", self.domain.trim(), self.user.trim())
        }
    }
}

pub fn target(id: &str) -> String {
    format!("Files/Identities/{id}")
}

fn store_path() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("Files").join("identities.json")
}

pub fn list() -> Vec<Identity> {
    fs::read_to_string(store_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn find(id: &str) -> Option<Identity> {
    list().into_iter().find(|i| i.id == id)
}

fn save_all(all: &[Identity]) -> Res<()> {
    let path = store_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Couldn't save identities: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(all).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| format!("Couldn't save identities: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("Couldn't save identities: {e}"))
}

fn new_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:x}{:x}", n, std::process::id())
}

/// Adds an identity (no `id`) or updates one. A blank password on update keeps the saved one.
pub fn save(id: Option<String>, name: &str, domain: &str, user: &str, password: Option<String>, color: &str) -> Res<Identity> {
    let (name, domain, user) = (name.trim(), domain.trim(), user.trim());
    if name.is_empty() {
        return Err("Give the identity a name, for example \u{201c}Server admin\u{201d}.".into());
    }
    if user.is_empty() {
        return Err("Type the user name.".into());
    }
    if user.contains('\\') && domain.is_empty() {
        return Err("Put the domain in the Domain field and only the user name in User name.".into());
    }
    let password = password.filter(|p| !p.is_empty());
    let mut all = list();
    let existing = id.as_ref().and_then(|i| all.iter().position(|x| &x.id == i));
    if id.is_some() && existing.is_none() {
        return Err("This identity no longer exists.".into());
    }
    if existing.is_none() && password.is_none() {
        return Err("Type the password.".into());
    }
    let ident = Identity {
        id: id.unwrap_or_else(new_id),
        name: name.into(),
        domain: domain.into(),
        user: user.into(),
        color: if color.is_empty() { "blue".into() } else { color.into() },
    };
    let t = target(&ident.id);
    match password {
        Some(mut p) => {
            let r = vault::write(&t, &ident.qualified(), &p);
            p.clear();
            r?;
        }
        None => {
            // Keep the saved password, but store it under the (possibly changed) user name.
            let (_, mut p) = vault::read(&t).map_err(|_| "The saved password is missing. Type the password again.".to_string())?;
            let r = vault::write(&t, &ident.qualified(), &p);
            p.clear();
            r?;
        }
    }
    match existing {
        Some(i) => all[i] = ident.clone(),
        None => all.push(ident.clone()),
    }
    save_all(&all)?;
    Ok(ident)
}

pub fn remove(id: &str) -> Res<()> {
    let mut all = list();
    all.retain(|i| i.id != id);
    save_all(&all)?;
    vault::delete(&target(id))
}

#[cfg(windows)]
pub mod vault {
    use super::Res;
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    const NOT_FOUND: i32 = 1168;

    pub fn write(target: &str, user: &str, password: &str) -> Res<()> {
        let mut t = crate::wide(target);
        let mut u = crate::wide(user);
        let mut blob: Vec<u8> = password.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let ok = unsafe {
            let mut c: CREDENTIALW = std::mem::zeroed();
            c.Type = CRED_TYPE_GENERIC;
            c.TargetName = t.as_mut_ptr();
            c.UserName = u.as_mut_ptr();
            c.CredentialBlobSize = blob.len() as u32;
            c.CredentialBlob = blob.as_mut_ptr();
            c.Persist = CRED_PERSIST_LOCAL_MACHINE;
            CredWriteW(&c, 0)
        } != 0;
        blob.iter_mut().for_each(|b| *b = 0);
        if ok {
            Ok(())
        } else {
            Err(format!("Windows Credential Manager didn't accept the password: {}", std::io::Error::last_os_error()))
        }
    }

    /// Returns (qualified user name, password).
    pub fn read(target: &str) -> Res<(String, String)> {
        let t = crate::wide(target);
        let mut p: *mut CREDENTIALW = std::ptr::null_mut();
        if unsafe { CredReadW(t.as_ptr(), CRED_TYPE_GENERIC, 0, &mut p) } == 0 {
            let e = std::io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(NOT_FOUND) {
                "The saved password for this identity is gone. Edit the identity and type it again.".into()
            } else {
                format!("Couldn't read the saved password: {e}")
            });
        }
        let out = unsafe {
            let c = &*p;
            let user = wstr(c.UserName);
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            let units: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
            (user, String::from_utf16_lossy(&units))
        };
        unsafe { CredFree(p as *const _) };
        Ok(out)
    }

    pub fn delete(target: &str) -> Res<()> {
        let t = crate::wide(target);
        if unsafe { CredDeleteW(t.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(NOT_FOUND) {
                return Err(format!("Couldn't remove the saved password: {e}"));
            }
        }
        Ok(())
    }

    unsafe fn wstr(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

#[cfg(not(windows))]
pub mod vault {
    use super::Res;
    pub fn write(_: &str, _: &str, _: &str) -> Res<()> {
        Err("Saved identities need Windows.".into())
    }
    pub fn read(_: &str) -> Res<(String, String)> {
        Err("Saved identities need Windows.".into())
    }
    pub fn delete(_: &str) -> Res<()> {
        Ok(())
    }
}

/// Makes the current thread use `user`'s credentials for network access (local files stay yours),
/// the way `runas /netonly` does. The password is checked by the server on first use, not here.
#[cfg(windows)]
pub fn impersonate_network_only(qualified: &str, password: &str) -> Res<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        ImpersonateLoggedOnUser, LogonUserW, LOGON32_LOGON_NEW_CREDENTIALS, LOGON32_PROVIDER_WINNT50,
    };
    let (domain, user) = match qualified.split_once('\\') {
        Some((d, u)) => (d.to_string(), u.to_string()),
        None => (String::new(), qualified.to_string()),
    };
    let u = crate::wide(&user);
    let d = crate::wide(&domain);
    let mut p = crate::wide(password);
    let mut token = std::ptr::null_mut();
    let ok = unsafe {
        LogonUserW(
            u.as_ptr(),
            if domain.is_empty() { std::ptr::null() } else { d.as_ptr() },
            p.as_ptr(),
            LOGON32_LOGON_NEW_CREDENTIALS,
            LOGON32_PROVIDER_WINNT50,
            &mut token,
        )
    } != 0;
    p.iter_mut().for_each(|c| *c = 0);
    if !ok {
        return Err(format!("Windows couldn't sign in as {qualified}: {}", std::io::Error::last_os_error()));
    }
    let ok = unsafe { ImpersonateLoggedOnUser(token) } != 0;
    let e = std::io::Error::last_os_error();
    unsafe { CloseHandle(token) };
    if ok {
        Ok(())
    } else {
        Err(format!("Windows couldn't act as {qualified}: {e}"))
    }
}

#[cfg(not(windows))]
pub fn impersonate_network_only(_: &str, _: &str) -> Res<()> {
    Err("Saved identities need Windows.".into())
}
