//! Which disks a job reads from and writes to, so jobs that use different disks can run at the same time. Two
//! partitions on one physical disk count as the same disk (running them together would only make both slower), and
//! a network path counts as its server.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// The disks of these paths, without repeats.
pub fn of(paths: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        for d in disk(Path::new(p)) {
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

/// Remembered per volume: asking Windows takes a moment, and volumes don't move between disks.
fn disk(p: &Path) -> Vec<String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    let root = root(p);
    let cache = CACHE.get_or_init(Default::default);
    if let Some(d) = cache.lock().unwrap().get(&root) {
        return d.clone();
    }
    let d = lookup(&root);
    cache.lock().unwrap().insert(root, d.clone());
    d
}

/// "c:\", "\\server\share\" (lowercase), or the path itself when Windows can't tell.
#[cfg(windows)]
fn root(p: &Path) -> String {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let w: Vec<u16> = p.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
    let mut buf = [0u16; 1024];
    let ok = unsafe { GetVolumePathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } != 0;
    let r = if ok { String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]) } else { p.to_string_lossy().into_owned() };
    r.to_lowercase()
}
#[cfg(not(windows))]
fn root(_: &Path) -> String {
    "/".into()
}

#[cfg(windows)]
fn lookup(root: &str) -> Vec<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, GetVolumeNameForVolumeMountPointW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    let unc = root.strip_prefix(r"\\?\unc\").map(|r| format!(r"\\{r}")).or_else(|| root.starts_with(r"\\").then(|| root.to_string()));
    if let Some(u) = unc.filter(|u| !u.starts_with(r"\\?\") && !u.starts_with(r"\\.\")) {
        let server = u.trim_start_matches('\\').split('\\').next().unwrap_or("").to_string();
        return vec![format!(r"net:\\{server}")];
    }
    let fallback = vec![format!("vol:{root}")];
    let w: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
    let mut name = [0u16; 64];
    if unsafe { GetVolumeNameForVolumeMountPointW(w.as_ptr(), name.as_mut_ptr(), name.len() as u32) } == 0 {
        return fallback; // a mapped network drive, a SUBST drive and the like
    }
    // "\\?\Volume{…}\" without the last backslash opens the volume itself; no rights are needed to ask this.
    let mut n: Vec<u16> = name[..name.iter().position(|&c| c == 0).unwrap_or(0)].to_vec();
    if n.last() == Some(&(b'\\' as u16)) {
        n.pop();
    }
    n.push(0);
    let h = unsafe { CreateFileW(n.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return fallback;
    }
    // VOLUME_DISK_EXTENTS: a count, then 24 bytes per extent that start with the disk number.
    let mut buf = [0u64; 3 * 16 + 1];
    let mut got = 0u32;
    let ok = unsafe { DeviceIoControl(h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, std::ptr::null(), 0, buf.as_mut_ptr() as _, (buf.len() * 8) as u32, &mut got, std::ptr::null_mut()) } != 0;
    unsafe { CloseHandle(h) };
    if !ok {
        return fallback;
    }
    let count = (buf[0] as u32).min(16) as usize;
    let mut out: Vec<String> = Vec::new();
    for i in 0..count {
        let d = format!("disk:{}", buf[1 + i * 3] as u32);
        if !out.contains(&d) {
            out.push(d);
        }
    }
    if out.is_empty() {
        fallback
    } else {
        out
    }
}
#[cfg(not(windows))]
fn lookup(root: &str) -> Vec<String> {
    vec![format!("vol:{root}")]
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn same_disk_for_the_same_drive_and_servers_by_name() {
        let t = std::env::temp_dir();
        let a = super::of(&[&t.to_string_lossy()]);
        assert_eq!(a.len(), 1, "{a:?}");
        assert!(a[0].starts_with("disk:"), "{a:?}");
        let sys = std::env::var("SystemDrive").unwrap_or("C:".into()) + "\\";
        assert_eq!(super::of(&[&t.to_string_lossy(), &sys]).len() >= 1, true);
        assert_eq!(super::of(&[r"\\nas\photos\2024", r"\\NAS\backup"]), vec![r"net:\\nas".to_string()]);
        // A folder that isn't there yet (extracting into a new folder) still has a disk.
        assert_eq!(super::of(&[&t.join("not here yet").join("deeper").to_string_lossy()]), a);
    }
}
