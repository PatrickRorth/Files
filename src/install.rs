//! What the installer was told, kept in files.ini next to files.exe:
//!
//!   [Files]
//!   Settings=D:\Settings\%USERNAME%   where settings are kept (a hidden "Files" folder inside it)
//!   Updates=0                         0: Files doesn't look for updates, 1: it does (the default)
//!
//! The installer writes it from `Settings="…"` and `Updates="0"` on its command line, and keeps it when Files is updated.
//! Without files.ini (or without a Settings line) settings stay where they always were: %LOCALAPPDATA%\Files, plus
//! the window's own storage that Tauri keeps in app storage.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Default, PartialEq)]
pub struct Install {
    /// The folder settings are kept in, from Settings=, when the installer was given one.
    pub settings: Option<PathBuf>,
    /// False when the installer was given Updates=0.
    pub updates: bool,
}

pub fn get() -> &'static Install {
    static I: OnceLock<Install> = OnceLock::new();
    I.get_or_init(|| {
        let ini = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("files.ini")));
        let bytes = ini.and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
        parse(&bytes, |name| std::env::var(name).ok())
    })
}

/// Reads files.ini. Windows writes it as UTF-16 (the installer starts it that way), but plain text works too.
fn parse(bytes: &[u8], env: impl Fn(&str) -> Option<String>) -> Install {
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)).into_owned()
    };
    let mut out = Install { settings: None, updates: true };
    let mut ours = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            ours = line.eq_ignore_ascii_case("[files]");
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim().trim_matches('"').trim();
        if !ours || v.is_empty() {
            continue;
        }
        match k.trim().to_ascii_lowercase().as_str() {
            "settings" => out.settings = Some(settings_folder(&expand(v, &env))),
            "updates" => out.updates = v != "0",
            _ => {}
        }
    }
    out
}

/// `%NAME%` becomes the environment variable, so one setting can give each person their own folder.
fn expand(s: &str, env: &impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        let Some(b) = rest[a + 1..].find('%') else { break };
        let name = &rest[a + 1..a + 1 + b];
        out.push_str(&rest[..a]);
        match env(name).filter(|_| !name.is_empty()) {
            Some(v) => out.push_str(&v),
            None => out.push_str(&rest[a..a + b + 2]),
        }
        rest = &rest[a + b + 2..];
    }
    out + rest
}

/// Settings="C:\Dokumenter" keeps them in C:\Dokumenter\Files, so the folder that is hidden is Files' own.
fn settings_folder(s: &str) -> PathBuf {
    let p = PathBuf::from(s.trim_end_matches(['\\', '/']));
    if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Files")) { p } else { p.join("Files") }
}

/// Where Files keeps its own files (identities, Robocopy jobs, the notes folder it uses, …).
pub fn data_dir() -> PathBuf {
    match &get().settings {
        Some(d) => {
            hide(d);
            d.clone()
        }
        // Asks Windows for the folder: Task Scheduler may start us without %LOCALAPPDATA% set.
        None => dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("Files"),
    }
}

/// Where the window keeps its settings (view, sort, pins, …), when Settings= moved them. None: Tauri's own place.
pub fn webview_dir() -> Option<PathBuf> {
    get().settings.as_ref().map(|_| data_dir().join("Window"))
}

/// Makes the settings folder and hides it. Once per run is enough.
fn hide(d: &Path) {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        let _ = std::fs::create_dir_all(d);
        #[cfg(windows)]
        unsafe {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, INVALID_FILE_ATTRIBUTES};
            let w: Vec<u16> = d.as_os_str().encode_wide().chain([0]).collect();
            let a = GetFileAttributesW(w.as_ptr());
            if a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_HIDDEN == 0 {
                SetFileAttributesW(w.as_ptr(), a | FILE_ATTRIBUTE_HIDDEN);
            }
        }
    });
}

/// True when Files is installed where this person can't write (Program Files) and Windows can't ask them to allow it,
/// so an update from inside Files can't install. Their administrator updates it instead.
pub fn admin_updates() -> bool {
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) else { return false };
    let probe = dir.join(format!(".files-write-test-{}", std::process::id()));
    if std::fs::write(&probe, b"").is_ok() {
        let _ = std::fs::remove_file(&probe);
        return false;
    }
    !can_elevate()
}

#[cfg(windows)]
pub(crate) fn can_elevate() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevationType, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut kind: i32 = 0;
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenElevationType, &mut kind as *mut i32 as *mut _, 4, &mut len) != 0;
        CloseHandle(token);
        // 1: UAC is off or this is a plain user's token, 2: already elevated, 3: an administrator Windows can elevate.
        ok && kind != 1
    }
}

#[cfg(not(windows))]
pub(crate) fn can_elevate() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        (name == "USERNAME").then(|| "ana".to_string())
    }

    fn utf16(s: &str) -> Vec<u8> {
        [0xFF, 0xFE].into_iter().chain(s.encode_utf16().flat_map(u16::to_le_bytes)).collect()
    }

    #[test]
    fn without_files_ini_nothing_changes() {
        assert_eq!(parse(b"", env), Install { settings: None, updates: true });
    }

    #[test]
    fn the_installer_s_choices_are_read() {
        let i = parse(&utf16("[Files]\r\nSettings=C:\\Dokumenter\r\nUpdates=0\r\n"), env);
        assert_eq!(i.settings, Some(PathBuf::from("C:\\Dokumenter\\Files")));
        assert!(!i.updates);
        let i = parse(&utf16("[files]\r\nupdates=1\r\nsettings=D:\\Søren\\Files\\\r\n"), env);
        assert_eq!(i.settings, Some(PathBuf::from("D:\\Søren\\Files")), "a folder already called Files is used as it is");
        assert!(i.updates);
    }

    #[test]
    fn each_person_can_get_their_own_folder() {
        let i = parse(b"[Files]\nSettings=\"D:\\Settings\\%USERNAME%\"\n", env);
        assert_eq!(i.settings, Some(PathBuf::from("D:\\Settings\\ana\\Files")));
        let i = parse(b"[Files]\nSettings=D:\\%NOPE%\\x\n", env);
        assert_eq!(i.settings, Some(PathBuf::from("D:\\%NOPE%\\x\\Files")), "an unknown variable stays as it was");
    }

    #[test]
    fn other_sections_and_empty_values_are_ignored() {
        let i = parse(b"[Other]\nUpdates=0\nSettings=C:\\x\n[Files]\nSettings=\nUpdates=\n", env);
        assert_eq!(i, Install { settings: None, updates: true });
    }
}
