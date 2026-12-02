//! Tool 4: who is using this file? Asks Windows Restart Manager which programs have a file open.

use serde::Serialize;
use std::path::Path;

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Locker {
    pub pid: u32,
    /// Process start time (FILETIME), so "End program" can't hit a new process that reused the PID.
    /// Sent as text: the 18-digit number doesn't survive as a JavaScript number.
    pub started: String,
    pub name: String,
    pub service: String,
    pub path: String,
    /// window, app, service, explorer, console, critical, unknown
    pub kind: String,
    pub is_self: bool,
}

/// Files to ask about: the file itself, or up to `limit` files inside a folder.
fn targets(path: &str, limit: usize) -> Vec<String> {
    let p = Path::new(path);
    if !p.is_dir() {
        return vec![path.to_string()];
    }
    let mut out = Vec::new();
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() && !ft.is_symlink() {
                stack.push(e.path());
            } else if ft.is_file() {
                out.push(e.path().to_string_lossy().into_owned());
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

#[cfg(windows)]
fn image_path(pid: u32) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(h);
        if ok {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}

#[cfg(windows)]
fn wstr(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

#[cfg(windows)]
pub fn who_locks(path: &str) -> Result<Vec<Locker>, String> {
    use windows_sys::Win32::System::RestartManager::{RmEndSession, RmGetList, RmRegisterResources, RmStartSession, RM_PROCESS_INFO};
    const ERROR_MORE_DATA: u32 = 234;
    let files = targets(path, 5000);
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let wide: Vec<Vec<u16>> = files.iter().map(|f| crate::wide(f)).collect();
    let ptrs: Vec<*const u16> = wide.iter().map(|w| w.as_ptr()).collect();
    unsafe {
        let mut session = 0u32;
        let mut key = [0u16; 64];
        let r = RmStartSession(&mut session, 0, key.as_mut_ptr());
        if r != 0 {
            return Err(format!("Windows couldn't start the check (error {r})."));
        }
        let result = (|| {
            let r = RmRegisterResources(session, ptrs.len() as u32, ptrs.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null());
            if r != 0 {
                return Err(format!("Windows couldn't check this item (error {r})."));
            }
            let mut list: Vec<RM_PROCESS_INFO> = Vec::new();
            for _ in 0..5 {
                let mut needed = 0u32;
                let mut count = list.capacity() as u32;
                let mut reasons = 0u32;
                let r = RmGetList(session, &mut needed, &mut count, if list.capacity() == 0 { std::ptr::null_mut() } else { list.as_mut_ptr() }, &mut reasons);
                if r == 0 {
                    list.set_len(count as usize);
                    break;
                }
                if r != ERROR_MORE_DATA {
                    return Err(format!("Windows couldn't list the programs (error {r})."));
                }
                list = Vec::with_capacity(needed as usize + 4);
            }
            let me = std::process::id();
            let mut out: Vec<Locker> = list
                .iter()
                .map(|p| {
                    let pid = p.Process.dwProcessId;
                    let ft = p.Process.ProcessStartTime;
                    let kind = match p.ApplicationType {
                        1 => "window",
                        2 => "app",
                        3 => "service",
                        4 => "explorer",
                        5 => "console",
                        1000 => "critical",
                        _ => "unknown",
                    };
                    Locker {
                        pid,
                        started: (((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64).to_string(),
                        name: wstr(&p.strAppName),
                        service: wstr(&p.strServiceShortName),
                        path: image_path(pid),
                        kind: kind.into(),
                        is_self: pid == me,
                    }
                })
                .collect();
            out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            out.dedup_by(|a, b| a.pid == b.pid);
            Ok(out)
        })();
        RmEndSession(session);
        result
    }
}

/// Ends a process, but only if it is still the one that was listed (same PID and start time).
#[cfg(windows)]
pub fn end_process(pid: u32, started: &str) -> Result<(), String> {
    let started: u64 = started.trim().parse().map_err(|_| "That program has already closed.".to_string())?;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};
    if pid == std::process::id() {
        return Err("Files can't end itself here. Close the file in Files instead.".into());
    }
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return Err("Windows didn't allow ending this program. It may need administrator rights, or it has already closed.".into());
        }
        let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u) = (z, z, z, z);
        let same = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0 && (((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64) == started;
        let r = if !same {
            Err("That program has already closed.".to_string())
        } else if TerminateProcess(h, 1) == 0 {
            Err(format!("Windows couldn't end the program: {}", std::io::Error::last_os_error()))
        } else {
            Ok(())
        };
        CloseHandle(h);
        r
    }
}

#[cfg(not(windows))]
pub fn who_locks(_: &str) -> Result<Vec<Locker>, String> {
    Err("This tool needs Windows.".into())
}

#[cfg(not(windows))]
pub fn end_process(_: u32, _: &str) -> Result<(), String> {
    Err("This tool needs Windows.".into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn finds_this_process_holding_a_file() {
        let p = std::env::temp_dir().join(format!("files-lock-{}.txt", std::process::id()));
        std::fs::write(&p, b"locked").unwrap();
        let held = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&p).unwrap();
        let list = who_locks(p.to_str().unwrap()).unwrap();
        assert!(list.iter().any(|l| l.is_self && l.pid == std::process::id()), "{list:?}");
        drop(held);
        let list = who_locks(p.to_str().unwrap()).unwrap();
        assert!(!list.iter().any(|l| l.is_self));
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn ends_another_program_holding_a_file() {
        let p = std::env::temp_dir().join(format!("files-lock-other-{}.txt", std::process::id()));
        std::fs::write(&p, b"locked").unwrap();
        let script = format!("$f=[IO.File]::Open('{}','Open','ReadWrite','None'); Start-Sleep 60", p.display());
        let mut child = std::process::Command::new("powershell.exe").args(["-NoProfile", "-Command", &script]).spawn().unwrap();
        let mut found = None;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if let Some(l) = who_locks(p.to_str().unwrap()).unwrap().into_iter().find(|l| l.pid == child.id()) {
                found = Some(l);
                break;
            }
        }
        let l = found.expect("the child process should be listed");
        assert!(end_process(l.pid, "1").is_err(), "a wrong start time must not end the program");
        end_process(l.pid, &l.started).unwrap();
        child.wait().unwrap();
        assert!(!who_locks(p.to_str().unwrap()).unwrap().iter().any(|x| x.pid == l.pid));
        std::fs::remove_file(&p).ok();
    }
}
