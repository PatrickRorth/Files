//! Files as the default file manager: reading the paths Windows starts us with, handing anything we can't show
//! back to File Explorer, and the per-user registry switch that sends folders to Files instead of Explorer.

use serde::Serialize;

/// What a start of files.exe asks for. `explorer` holds the original arguments when they should go to File Explorer.
#[derive(Serialize, Debug, Default, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OpenRequest {
    pub paths: Vec<String>,
    /// From `/select,<path>`: open its folder with this item selected.
    pub select: Option<String>,
    #[serde(skip)]
    pub explorer: Option<Vec<String>>,
}

/// Things only File Explorer can show: Control Panel, `shell:` folders, `::{CLSID}` items, search results.
fn explorer_only(a: &str) -> bool {
    let l = a.to_ascii_lowercase();
    l.starts_with("::") || l.starts_with("shell:") || l.starts_with("search-ms:") || l.contains("\\::{")
}

/// Reads the command line the way explorer.exe does: paths, `/select,<path>`, and `/e,` `/root,` `/n` prefixes.
pub fn parse_args(args: &[String], cwd: &std::path::Path) -> OpenRequest {
    let mut req = OpenRequest::default();
    let rest: Vec<String> = args.iter().skip(1).filter(|a| !a.starts_with("--")).cloned().collect();
    let mut select_next = false;
    for raw in &rest {
        let mut a = raw.trim().trim_matches('"').to_string();
        for pre in ["/select,", "/e,", "/root,", "/n,"] {
            if a.len() >= pre.len() && a[..pre.len()].eq_ignore_ascii_case(pre) {
                if pre == "/select," {
                    select_next = true;
                }
                a = a[pre.len()..].trim().trim_matches('"').to_string();
            }
        }
        let lower = a.to_ascii_lowercase();
        // The "This PC" icon (see EXTRA_HOSTS) asks for the PC overview.
        if lower == "/pc" {
            req.paths.push("::pc".into());
            continue;
        }
        if a.is_empty() || lower == "/select" || lower == "/e" || lower == "/n" || lower == "/separate" {
            if lower == "/select" {
                select_next = true;
            }
            continue;
        }
        if explorer_only(&a) {
            req.explorer = Some(rest.clone());
            return req;
        }
        let p = std::path::Path::new(&a);
        let full = if p.is_absolute() || a.starts_with("\\\\") { p.to_path_buf() } else { cwd.join(p) };
        let s = full.to_string_lossy().into_owned();
        if !full.exists() {
            // Not something Files can open (a path that doesn't exist, or a name only Explorer knows).
            req.explorer = Some(rest.clone());
            return req;
        }
        if select_next || full.is_file() {
            req.select = Some(s);
            select_next = false;
        } else {
            req.paths.push(s);
        }
    }
    req
}

/// Starts File Explorer itself with these arguments (never through the folder "open" verb, which may be Files).
#[cfg(windows)]
pub fn run_explorer(args: &[String]) {
    use std::os::windows::process::CommandExt;
    let line = args.iter().map(|a| if a.contains(' ') && !a.contains('"') { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" ");
    let _ = std::process::Command::new(explorer_exe()).raw_arg(line).spawn();
}

#[cfg(windows)]
pub fn explorer_exe() -> String {
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    format!("{win}\\explorer.exe")
}

/* ---------- The registry switch ---------- */

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// Folders open in Files.
    pub enabled: bool,
    /// The registry points at a different files.exe (for example an older build somewhere else).
    pub other_exe: Option<String>,
    pub exe: String,
}

const CLASSES: [&str; 2] = ["Directory", "Drive"];
const VERB: &str = "openinfiles";
/// "This PC / Home" window that Win+E opens.
const WIN_E: &str = "CLSID\\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\\shell\\opennewwindow\\command";
const BACKUP: &str = "Software\\Files\\DefaultFileManager";
/// Explorer's own places that open from the desktop, Start and the navigation pane: (backup name, key, argument).
/// Launching File Explorer itself (taskbar, Start, `explorer.exe` with no arguments) goes through WIN_E.
const EXTRA_HOSTS: [(&str, &str, &str); 2] = [
    ("ThisPC", "CLSID\\{20D04FE0-3AEA-1069-A2D8-08002B30309D}", " /pc"),
    ("Home", "CLSID\\{f874310e-b6b7-47dc-bc84-b9e6b38f5903}", ""),
];

/// Saves what is under `key\shell` before Files changes it (once per place, also for users who turned
/// the switch on before this place was added).
#[cfg(windows)]
fn backup_extra(name: &str, key: &str) -> Result<(), String> {
    if reg::get(BACKUP, Some(&format!("{name}Saved"))).is_some() {
        return Ok(());
    }
    let k = classes(key);
    let shell = format!("{k}\\shell");
    if !reg::exists(&k) {
        reg::set(BACKUP, Some(&format!("{name}KeyNone")), "1")?;
    } else if !reg::exists(&shell) {
        reg::set(BACKUP, Some(&format!("{name}ShellKeyNone")), "1")?;
    } else if let Some(v) = reg::get(&shell, None) {
        reg::set(BACKUP, Some(&format!("{name}Shell")), &v)?;
    }
    reg::set(BACKUP, Some(&format!("{name}Saved")), "1")
}

/// Puts `key` back the way backup_extra found it. Without a backup, only Files's own verb is removed.
#[cfg(windows)]
fn restore_extra(name: &str, key: &str) -> Result<(), String> {
    let k = classes(key);
    let shell = format!("{k}\\shell");
    reg::delete_tree(&format!("{shell}\\{VERB}"));
    let saved = |s: &str| reg::get(BACKUP, Some(&format!("{name}{s}")));
    if saved("Saved").is_none() {
        if reg::get(&shell, None).is_some_and(|v| v == VERB) {
            reg::delete_value(&shell, None);
        }
        return Ok(());
    }
    if saved("KeyNone").is_some() {
        reg::delete_tree(&k);
    } else if saved("ShellKeyNone").is_some() {
        reg::delete_tree(&shell);
    } else if let Some(v) = saved("Shell") {
        reg::set(&shell, None, &v)?;
    } else {
        reg::delete_value(&shell, None);
    }
    Ok(())
}

#[cfg(windows)]
mod reg {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn name_ptr(n: &Option<Vec<u16>>) -> *const u16 {
        n.as_ref().map_or(std::ptr::null(), |v| v.as_ptr())
    }

    /// Reads a text value under HKCU (`name` None = the key's default value).
    pub fn get(path: &str, name: Option<&str>) -> Option<String> {
        let p = w(path);
        let n = name.map(w);
        unsafe {
            let mut len = 0u32;
            if RegGetValueW(HKEY_CURRENT_USER, p.as_ptr(), name_ptr(&n), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut len) != ERROR_SUCCESS {
                return None;
            }
            let mut buf = vec![0u16; (len as usize / 2) + 1];
            let mut len2 = (buf.len() * 2) as u32;
            if RegGetValueW(HKEY_CURRENT_USER, p.as_ptr(), name_ptr(&n), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len2) != ERROR_SUCCESS {
                return None;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..end]))
        }
    }

    pub fn set(path: &str, name: Option<&str>, value: &str) -> Result<(), String> {
        let p = w(path);
        let n = name.map(w);
        let v = w(value);
        let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, p.as_ptr(), name_ptr(&n), REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32) };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("Windows didn't allow changing the setting (error {r})."))
        }
    }

    pub fn delete_value(path: &str, name: Option<&str>) {
        let p = w(path);
        let n = name.map(w);
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, p.as_ptr(), name_ptr(&n)) };
    }

    pub fn delete_tree(path: &str) {
        let p = w(path);
        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, p.as_ptr());
            RegDeleteKeyW(HKEY_CURRENT_USER, p.as_ptr());
        }
    }

    pub fn exists(path: &str) -> bool {
        let p = w(path);
        unsafe {
            let mut k: HKEY = std::ptr::null_mut();
            let ok = RegOpenKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, KEY_READ, &mut k) == ERROR_SUCCESS;
            if ok {
                RegCloseKey(k);
            }
            ok
        }
    }
}

fn classes(sub: &str) -> String {
    format!("Software\\Classes\\{sub}")
}

fn exe_path() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(windows)]
fn notify_shell() {
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
}

#[cfg(windows)]
pub fn status() -> Status {
    let exe = exe_path();
    let cmd = reg::get(&classes(&format!("Directory\\shell\\{VERB}\\command")), None);
    let on = reg::get(&classes("Directory\\shell"), None).is_some_and(|v| v == VERB) && cmd.is_some();
    let target = cmd.as_deref().and_then(|c| c.split('"').nth(1)).map(String::from);
    let other_exe = target.filter(|t| on && !t.eq_ignore_ascii_case(&exe));
    Status { enabled: on, other_exe, exe }
}

/// Sends folders, drives and Win+E to this files.exe. What was there before is saved first, so `disable` restores it.
#[cfg(windows)]
pub fn enable() -> Result<Status, String> {
    let exe = exe_path();
    if exe.is_empty() {
        return Err("Files couldn't find its own program file.".into());
    }
    if !reg::exists(BACKUP) {
        for c in CLASSES {
            match reg::get(&classes(&format!("{c}\\shell")), None) {
                Some(v) => reg::set(BACKUP, Some(&format!("{c}Shell")), &v)?,
                None => reg::set(BACKUP, Some(&format!("{c}ShellNone")), "1")?,
            }
        }
        let win_e = classes(WIN_E);
        if reg::exists(&win_e) {
            reg::set(BACKUP, Some("WinECommand"), &reg::get(&win_e, None).unwrap_or_default())?;
            reg::set(BACKUP, Some("WinEDelegate"), &reg::get(&win_e, Some("DelegateExecute")).unwrap_or_default())?;
        } else {
            reg::set(BACKUP, Some("WinENone"), "1")?;
        }
    }
    for c in CLASSES {
        reg::set(&classes(&format!("{c}\\shell\\{VERB}")), None, "Open in Files")?;
        reg::set(&classes(&format!("{c}\\shell\\{VERB}")), Some("Icon"), &format!("\"{exe}\",0"))?;
        reg::set(&classes(&format!("{c}\\shell\\{VERB}\\command")), None, &format!("\"{exe}\" \"%1\""))?;
        reg::set(&classes(&format!("{c}\\shell")), None, VERB)?;
    }
    reg::set(&classes(WIN_E), None, &format!("\"{exe}\""))?;
    reg::set(&classes(WIN_E), Some("DelegateExecute"), "")?;
    for (name, key, arg) in EXTRA_HOSTS {
        backup_extra(name, key)?;
        let verb = classes(&format!("{key}\\shell\\{VERB}"));
        reg::set(&verb, None, "Open in Files")?;
        reg::set(&verb, Some("Icon"), &format!("\"{exe}\",0"))?;
        reg::set(&format!("{verb}\\command"), None, &format!("\"{exe}\"{arg}"))?;
        reg::set(&classes(&format!("{key}\\shell")), None, VERB)?;
    }
    notify_shell();
    Ok(status())
}

/// Puts File Explorer back exactly as it was before `enable`.
#[cfg(windows)]
pub fn disable() -> Result<Status, String> {
    for c in CLASSES {
        reg::delete_tree(&classes(&format!("{c}\\shell\\{VERB}")));
        let shell = classes(&format!("{c}\\shell"));
        match reg::get(BACKUP, Some(&format!("{c}Shell"))) {
            Some(v) => reg::set(&shell, None, &v)?,
            None => reg::delete_value(&shell, None),
        }
    }
    let win_e = classes(WIN_E);
    if reg::get(BACKUP, Some("WinENone")).is_some() || !reg::exists(BACKUP) {
        // Remove only what Files added: the whole {52205fd8…} key under HKCU didn't exist before.
        reg::delete_tree(&classes("CLSID\\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}"));
    } else {
        reg::set(&win_e, None, &reg::get(BACKUP, Some("WinECommand")).unwrap_or_default())?;
        reg::set(&win_e, Some("DelegateExecute"), &reg::get(BACKUP, Some("WinEDelegate")).unwrap_or_default())?;
    }
    for (name, key, _) in EXTRA_HOSTS {
        restore_extra(name, key)?;
    }
    reg::delete_tree(BACKUP);
    notify_shell();
    Ok(status())
}

#[cfg(not(windows))]
pub fn status() -> Status {
    Status { enabled: false, other_exe: None, exe: exe_path() }
}
#[cfg(not(windows))]
pub fn enable() -> Result<Status, String> {
    Err("This needs Windows.".into())
}
#[cfg(not(windows))]
pub fn disable() -> Result<Status, String> {
    Err("This needs Windows.".into())
}
#[cfg(not(windows))]
pub fn run_explorer(_: &[String]) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        std::iter::once("files.exe").chain(v.iter().copied()).map(String::from).collect()
    }

    #[test]
    fn reads_explorer_style_arguments() {
        let tmp = std::env::temp_dir();
        let dir = tmp.join(format!("files-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.txt");
        std::fs::write(&file, b"x").unwrap();
        let (d, f) = (dir.to_string_lossy().to_string(), file.to_string_lossy().to_string());

        assert_eq!(parse_args(&a(&[]), &tmp), OpenRequest::default());
        assert_eq!(parse_args(&a(&[&d]), &tmp).paths, vec![d.clone()]);
        assert_eq!(parse_args(&a(&[&format!("/select,{f}")]), &tmp).select, Some(f.clone()));
        assert_eq!(parse_args(&a(&["/select,", &f]), &tmp).select, Some(f.clone()));
        assert_eq!(parse_args(&a(&[&format!("/e,{d}")]), &tmp).paths, vec![d.clone()]);
        assert_eq!(parse_args(&a(&[&f]), &tmp).select, Some(f.clone()), "a file opens its folder with it selected");
        let rel = parse_args(&a(&[&format!("files-args-{}", std::process::id())]), &tmp);
        assert_eq!(rel.paths, vec![d.clone()], "relative paths use the working folder");
        assert!(parse_args(&a(&["::{26EE0668-A00A-44D7-9371-BEB064C98683}"]), &tmp).explorer.is_some(), "Control Panel goes to Explorer");
        assert!(parse_args(&a(&["shell:Downloads"]), &tmp).explorer.is_some());
        assert_eq!(parse_args(&a(&["/pc"]), &tmp).paths, vec!["::pc".to_string()], "the This PC icon opens the PC overview");
        assert!(parse_args(&a(&["C:\\no\\such\\folder"]), &tmp).explorer.is_some());
        assert_eq!(parse_args(&a(&["--broker-ish-flag", &d]), &tmp).paths, vec![d.clone()]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
