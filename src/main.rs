// Files: a file explorer. The Rust side does all file-system work;
// the UI in `ui/` calls these commands through Tauri's `invoke`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod archive;
mod broker;
mod cloud;
mod default_fm;
mod elevate;
mod dragout;
mod menuhost;
mod forcedel;
mod gitops;
mod gitstat;
mod queue;
mod recycle;
mod identity;
mod network;
mod rdp;
mod notes;
mod versions;
mod shell;
mod shellmenu;
mod terminal;
mod tools;
mod install;
mod update;

use broker::Brokers;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Res<T> = Result<T, String>;

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Entry {
    name: String,
    path: String,
    dir: bool,
    size: u64,
    modified: f64,
    created: f64,
    hidden: bool,
    system: bool,
    readonly: bool,
    link: bool,
    /// Only in the cloud: reading it downloads it.
    cloud: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Drive {
    path: String,
    letter: String,
    label: String,
    kind: String,
    total: u64,
    free: u64,
    /// \\server\share for a mapped network drive.
    remote: String,
    /// Hidden by Windows policy (Explorer's NoDrives), so Files doesn't list it either.
    hidden: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    id: String,
    name: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FolderSize {
    size: u64,
    files: u64,
    folders: u64,
    partial: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrashEntry {
    id: String,
    name: String,
    original: String,
    deleted: f64,
}

/* ---------- helpers ---------- */

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

fn friendly(e: io::Error) -> String {
    match e.raw_os_error() {
        Some(1326) => return "The user name or password for this identity is wrong. Fix it in Settings \u{203a} Identities.".into(),
        Some(1327) | Some(1330) | Some(1331) | Some(1907) => {
            return "Windows refused this account. It may be disabled, expired, or need a new password.".into()
        }
        Some(1311) => return "No sign-in server for this domain can be reached right now.".into(),
        Some(53) | Some(67) => return "Windows can't find that network location. Check the server and share name.".into(),
        Some(32) | Some(33) => return "It's open in another program. Close it there, then try again.".into(),
        Some(1219) => return "You're already connected to this server with another user name. Use a tab with that identity instead.".into(),
        _ => {}
    }
    match e.kind() {
        io::ErrorKind::PermissionDenied => {
            "Access is denied. You don't have permission to open or change this item.".into()
        }
        io::ErrorKind::NotFound => {
            "The item could not be found. It may have been moved or deleted.".into()
        }
        io::ErrorKind::AlreadyExists => "An item with that name already exists here.".into(),
        _ => e.to_string(),
    }
}

fn millis(t: io::Result<SystemTime>) -> f64 {
    t.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

#[cfg(windows)]
fn attrs(md: &fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes()
}
#[cfg(not(windows))]
fn attrs(_: &fs::Metadata) -> u32 {
    0
}

fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn make_entry(path: &Path) -> Option<Entry> {
    // Names ending in a dot or space only answer to their exact (verbatim) path.
    let sm = fs::symlink_metadata(path).or_else(|_| fs::symlink_metadata(forcedel::verbatim(path))).ok()?;
    Some(entry_of(path, sm))
}

/// Same, when the item's own metadata (not what a link points to) is already known.
fn entry_of(path: &Path, sm: fs::Metadata) -> Entry {
    let link = sm.file_type().is_symlink();
    let md = if link {
        fs::metadata(path).unwrap_or_else(|_| sm.clone())
    } else {
        sm.clone()
    };
    let a = attrs(&sm);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| lossy(path));
    let dir = md.is_dir();
    Entry {
        hidden: a & 0x2 != 0 || (!cfg!(windows) && name.starts_with('.')),
        system: a & 0x4 != 0,
        readonly: md.permissions().readonly(),
        size: if dir { 0 } else { md.len() },
        modified: millis(md.modified()),
        created: millis(md.created()),
        path: lossy(path),
        cloud: cloud::only(&md),
        name,
        dir,
        link,
    }
}

fn check_name(name: &str) -> Res<()> {
    let n = name.trim();
    if n.is_empty() {
        return Err("Type a name.".into());
    }
    if n.chars().any(|c| "<>:\"/\\|?*".contains(c) || (c as u32) < 32) {
        return Err("A name can't contain any of these characters: \\ / : * ? \" < > |".into());
    }
    if n.ends_with('.') {
        return Err("A name can't end with a period.".into());
    }
    let stem = n.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"];
    let numbered = (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit();
    if reserved.contains(&stem.as_str()) || numbered {
        return Err(format!("\"{n}\" is reserved by Windows. Choose a different name."));
    }
    Ok(())
}

fn split_name(name: &str, is_dir: bool) -> (String, String) {
    if is_dir {
        return (name.to_string(), String::new());
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.to_string(), String::new()),
    }
}

/// A free path in `dir` for `name`. Copies get Explorer-style "name - Copy" names.
fn unique_path(dir: &Path, name: &str, is_dir: bool, copy: bool) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = split_name(name, is_dir);
    if copy {
        let c = dir.join(format!("{stem} - Copy{ext}"));
        if !c.exists() {
            return c;
        }
        let mut n = 2;
        loop {
            let c = dir.join(format!("{stem} - Copy ({n}){ext}"));
            if !c.exists() {
                return c;
            }
            n += 1;
        }
    }
    let mut n = 2;
    loop {
        let c = dir.join(format!("{stem} ({n}){ext}"));
        if !c.exists() {
            return c;
        }
        n += 1;
    }
}

fn copy_rec(src: &Path, dst: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(src)?;
    if md.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_rec(&e.path(), &dst.join(e.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(src, dst).map(|_| ())
    }
}

fn remove_any(p: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(p)?;
    if md.is_dir() {
        fs::remove_dir_all(p)
    } else if md.file_type().is_symlink() && fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false) {
        fs::remove_dir(p)
    } else {
        fs::remove_file(p)
    }
}

/// A file that gets replaced goes to the Recycle Bin, so a wrong "Replace" can be undone (tests delete it). On a drive
/// without one (network, USB stick) it is gone for good; the window says so before you choose Replace.
fn discard_replaced(p: &Path) -> Res<()> {
    #[cfg(test)]
    {
        remove_any(p).map_err(friendly)
    }
    #[cfg(not(test))]
    {
        if !recycle::has_bin(p) {
            return remove_any(p).map_err(friendly);
        }
        trash::delete(p).map_err(|e| match forcedel::in_use(p) {
            Some(f) => match recycle::programs(&f.to_string_lossy()) {
                by if by.is_empty() => "it's open in another program".into(),
                by => format!("it's open in {}", by.join(", ")),
            },
            None => e.to_string(),
        })
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        win_key(a) == win_key(b)
    } else {
        a == b
    }
}

/// A path as Windows compares it: case-insensitive, / and \ the same, no trailing slash.
fn win_key(p: &Path) -> String {
    lossy(p).replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn is_within(child: &Path, parent: &Path) -> bool {
    if cfg!(windows) {
        let c = win_key(child);
        let mut p = win_key(parent);
        if !p.ends_with('\\') {
            p.push('\\');
        }
        c.starts_with(&p) || same_path(child, parent)
    } else {
        child.starts_with(parent)
    }
}

fn name_of(p: &Path) -> Res<String> {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| "A whole drive can't be copied or moved.".to_string())
}

/* ---------- listing ---------- */

/// How many of the most recently changed files in a folder are looked up one by one (see `op_list_dir`).
const CHECK_NEWEST: usize = 500;

fn op_list_dir(path: &str) -> Res<Vec<Entry>> {
    network::check_reachable(path)?;
    // \\server lists its shares as folders.
    if let Some(server) = network::server_of(path) {
        return Ok(network::shares(server)?.into_iter().map(|sh| share_entry(server, sh)).collect());
    }
    let rd = match fs::read_dir(path) {
        Ok(rd) => rd,
        // A ZIP file, or a folder inside one, lists like a folder.
        Err(e) => match archive::split(path) {
            Some((zip, inner)) => {
                let base = path.trim_end_matches(['\\', '/']);
                return Ok(archive::list(&zip, &inner)?.iter().map(|it| zip_entry(base, it)).collect());
            }
            None => return Err(friendly(e)),
        },
    };
    // Windows hands out every item's details along with its name, so a big folder needs no lookup per item.
    // Those details lag behind for a file that a program is still writing to, so the newest files are looked up.
    let mut items: Vec<(PathBuf, fs::Metadata)> = rd.flatten().filter_map(|e| Some((e.path(), e.metadata().ok()?))).collect();
    if items.len() > CHECK_NEWEST {
        let newest = |m: &fs::Metadata| m.modified().ok().max(m.created().ok());
        items.select_nth_unstable_by(CHECK_NEWEST, |a, b| newest(&b.1).cmp(&newest(&a.1)));
    }
    Ok(items
        .into_iter()
        .enumerate()
        .map(|(i, (p, m))| {
            let fresh = if i < CHECK_NEWEST && !m.is_dir() { fs::symlink_metadata(forcedel::verbatim(&p)).ok() } else { None };
            entry_of(&p, fresh.unwrap_or(m))
        })
        .collect())
}

fn share_entry(server: &str, sh: network::Share) -> Entry {
    Entry {
        path: format!("\\\\{server}\\{}", sh.name),
        name: sh.name,
        dir: true,
        size: 0,
        modified: 0.0,
        created: 0.0,
        hidden: sh.special,
        system: false,
        readonly: false,
        link: false,
        cloud: false,
    }
}

/// An entry inside a ZIP, shown at `<folder path><its name>`.
fn zip_entry(base: &str, it: &archive::Item) -> Entry {
    let name = it.name.rsplit('/').next().unwrap_or(&it.name).to_string();
    Entry {
        path: format!("{base}{}{name}", std::path::MAIN_SEPARATOR),
        name,
        dir: it.dir,
        size: it.size,
        modified: it.modified,
        created: it.modified,
        hidden: false,
        system: false,
        readonly: true,
        link: false,
        cloud: false,
    }
}

fn op_stat_many(paths: &[String]) -> Vec<Entry> {
    paths
        .iter()
        .filter_map(|p| {
            if let Some(server) = network::server_of(p) {
                let name = server.to_string();
                return Some(Entry { path: format!("\\\\{name}"), name, dir: true, size: 0, modified: 0.0, created: 0.0, hidden: false, system: false, readonly: true, link: false, cloud: false });
            }
            make_entry(Path::new(p)).or_else(|| {
                let (zip, inner) = archive::split(p)?;
                let it = archive::stat(&zip, &inner)?;
                let parent = Path::new(p).parent().map(lossy).unwrap_or_default();
                Some(zip_entry(parent.trim_end_matches(['\\', '/']), &it))
            })
        })
        .collect()
}

/// Extracts a file inside a ZIP to a temporary folder (to open or preview it) and returns that path.
#[tauri::command]
async fn zip_temp(path: String) -> Res<String> {
    blocking(move || {
        let (zip, inner) = archive::split(&path).ok_or("That file isn't inside a ZIP.")?;
        archive::to_temp(&zip, &inner).map(|p| lossy(&p))
    })
    .await
}

/// Is 7-Zip installed (for 7z, rar and the other archive types)?
#[tauri::command]
fn seven_zip_found() -> bool {
    archive::seven_zip().is_some()
}

#[tauri::command]
async fn list_dir(b: tauri::State<'_, Brokers>, path: String, identity: Option<String>) -> Res<Vec<Entry>> {
    routed(&b, identity, "list_dir", json!({ "path": path })).await
}

#[tauri::command]
async fn stat_many(b: tauri::State<'_, Brokers>, paths: Vec<String>, identity: Option<String>) -> Res<Vec<Entry>> {
    routed(&b, identity, "stat_many", json!({ "paths": paths })).await
}

#[tauri::command]
fn places() -> Vec<Place> {
    let list = [
        ("home", dirs::home_dir()),
        ("desktop", dirs::desktop_dir()),
        ("documents", dirs::document_dir()),
        ("downloads", dirs::download_dir()),
        ("pictures", dirs::picture_dir()),
        ("music", dirs::audio_dir()),
        ("videos", dirs::video_dir()),
    ];
    let names = ["Home", "Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos"];
    list.into_iter()
        .zip(names)
        .filter_map(|((id, p), name)| {
            let p = p?;
            if !p.is_dir() {
                return None;
            }
            let name = if id == "home" {
                p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.into())
            } else {
                name.to_string()
            };
            Some(Place { id: id.into(), name, path: lossy(&p) })
        })
        .collect()
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Drives Windows hides from File Explorer by policy ("NoDrives", bit 0 = A:), from HKCU and HKLM.
/// FILES_TEST_NODRIVES (a number) replaces the registry, for tests.
#[cfg(windows)]
fn hidden_drive_mask() -> u32 {
    if let Some(v) = std::env::var("FILES_TEST_NODRIVES").ok().and_then(|v| v.trim().parse::<u32>().ok()) {
        return v;
    }
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer");
    let name = wide("NoDrives");
    let mut mask = 0u32;
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut v = [0u8; 8];
        let mut len = v.len() as u32;
        let ok = unsafe { RegGetValueW(root, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD | RRF_RT_REG_BINARY, std::ptr::null_mut(), v.as_mut_ptr().cast(), &mut len) } == 0;
        if ok && len >= 4 {
            mask |= u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
        }
    }
    mask
}

#[cfg(windows)]
fn list_drives() -> Vec<Drive> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    let mask = unsafe { GetLogicalDrives() };
    let hide = hidden_drive_mask();
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = ((b'A' + i as u8) as char).to_string();
        let root = format!("{letter}:\\");
        let w = wide(&root);
        let kind = match unsafe { GetDriveTypeW(w.as_ptr()) } {
            2 => "removable",
            3 => "fixed",
            4 => "network",
            5 => "cdrom",
            6 => "ram",
            _ => "unknown",
        };
        let mut buf = [0u16; 261];
        let ok = unsafe {
            GetVolumeInformationW(
                w.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        } != 0;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
        let mut label = if ok { String::from_utf16_lossy(&buf[..end]) } else { String::new() };
        if label.is_empty() {
            label = match kind {
                "removable" => "USB Drive",
                "network" => "Network Drive",
                "cdrom" => "DVD Drive",
                _ => "Local Disk",
            }
            .into();
        }
        let (total, free) = if ok {
            (fs2::total_space(&root).unwrap_or(0), fs2::available_space(&root).unwrap_or(0))
        } else {
            (0, 0)
        };
        let remote = if kind == "network" { network::remote_of(&format!("{letter}:")).unwrap_or_default() } else { String::new() };
        out.push(Drive { path: root, letter, label, kind: kind.into(), total, free, remote, hidden: hide & (1 << i) != 0 });
    }
    out
}

#[cfg(not(windows))]
fn list_drives() -> Vec<Drive> {
    vec![Drive {
        path: "/".into(),
        letter: "/".into(),
        label: "File System".into(),
        kind: "fixed".into(),
        total: fs2::total_space("/").unwrap_or(0),
        free: fs2::available_space("/").unwrap_or(0),
        remote: String::new(),
        hidden: false,
    }]
}

/// Free drive letters for mapping a share (Z: first).
#[tauri::command]
fn net_free_letters() -> Vec<String> {
    network::free_letters()
}

/// Maps `remote` (\\server\share) to `letter`, as you or as a saved identity.
#[tauri::command]
async fn net_map(letter: String, remote: String, identity: Option<String>, remember: bool) -> Res<()> {
    blocking(move || {
        let user = match identity.filter(|i| !i.is_empty()) {
            Some(id) => {
                let who = identity::find(&id).ok_or("That identity was removed.")?;
                let (_, password) = identity::vault::read(&identity::target(&id))?;
                Some((who.qualified(), password))
            }
            None => None,
        };
        network::map_drive(&letter, &remote, user, remember)
    })
    .await
}

#[tauri::command]
async fn net_unmap(letter: String) -> Res<()> {
    blocking(move || network::unmap_drive(&letter)).await
}

#[tauri::command]
async fn drives() -> Res<Vec<Drive>> {
    blocking(|| Ok(list_drives())).await
}

/* ---------- opening ---------- */

/// An error if `path` no longer exists (the verbatim form answers for names ending in a dot or space).
fn check_there(path: &Path) -> Res<()> {
    match fs::symlink_metadata(path).or_else(|_| fs::symlink_metadata(forcedel::verbatim(path))) {
        Err(_) if archive::split(&lossy(path)).is_some() => Err("This is inside an archive. Copy it out first.".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!("“{}” isn't there any more.", path.file_name().unwrap_or(path.as_os_str()).to_string_lossy())),
        _ => Ok(()),
    }
}

/// Opens a file the way a double-click in File Explorer does: programs start (with the UAC or "Open File -
/// Security Warning" prompt when Windows wants one, and their own folder as working folder), other files open
/// in their app, and a file type without an app shows "How do you want to open this file?".
#[cfg(windows)]
fn shell_open(path: &str) -> Res<()> {
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};
    const SEE_MASK_NOASYNC: u32 = 0x100;
    const SW_SHOWNORMAL: i32 = 1;
    unsafe {
        // The shell wants COM on the calling thread (this is a worker thread, so it can't clash with the UI).
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE);
    }
    let file = wide(path);
    let dir = Path::new(path).parent().map(|d| wide(&d.to_string_lossy())).unwrap_or_else(|| vec![0]);
    let run = |verb: Option<&str>| -> Result<(), i32> {
        let v = verb.map(wide);
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOASYNC;
        info.lpVerb = v.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
        info.lpFile = file.as_ptr();
        info.lpDirectory = dir.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        if unsafe { ShellExecuteExW(&mut info) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        }
    };
    match run(None) {
        Ok(()) | Err(1223) => Ok(()), // 1223: you said No to the UAC or security prompt
        Err(1155) => run(Some("openas")).or_else(|e| if e == 1223 { Ok(()) } else { Err(e) }).map_err(|e| format!("Windows couldn't open this item: {}", std::io::Error::from_raw_os_error(e))),
        Err(e) => Err(format!("Windows couldn't open this item: {}", friendly(std::io::Error::from_raw_os_error(e)))),
    }
}

#[cfg(not(windows))]
fn shell_open(path: &str) -> Res<()> {
    open::that_detached(path).map_err(|e| format!("Couldn't open this item: {e}"))
}

#[tauri::command]
async fn open_path(path: String) -> Res<()> {
    blocking(move || open_path_now(&path)).await
}

fn open_path_now(path: &str) -> Res<()> {
    // ShellExecuteEx reports success for a file that's gone, so say it here.
    check_there(Path::new(path))?;
    shell_open(path)
}

#[tauri::command]
fn open_terminal(path: String) -> Res<()> {
    #[cfg(windows)]
    {
        if std::process::Command::new("wt").args(["-d", &path]).spawn().is_ok() {
            return Ok(());
        }
        std::process::Command::new("cmd")
            .args(["/C", "start", "", "powershell", "-NoExit"])
            .current_dir(&path)
            .spawn()
            .map(|_| ())
            .map_err(friendly)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("Opening a terminal is only supported on Windows.".into())
    }
}

/// Terminal in `path` as administrator, as the account picked in the sign-in window. False when you said no.
#[tauri::command]
async fn open_terminal_admin(path: String, auth: elevate::Auth) -> Res<bool> {
    blocking(move || terminal::as_admin(&path, &auth)).await
}

/* ---------- administrator ---------- */

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdminInfo {
    /// You, as DOMAIN\user.
    me: String,
    /// Windows can make your account administrator (it is one).
    can_me: bool,
}

/// Who may sign in as administrator, for the sign-in window.
#[tauri::command]
fn admin_info() -> AdminInfo {
    let (me, can_me) = elevate::me();
    AdminInfo { me, can_me }
}

/// File changes Windows refused you, done as administrator.
#[tauri::command]
async fn admin_files(ops: Vec<elevate::FileOp>, auth: elevate::Auth) -> Res<()> {
    blocking(move || {
        let script = elevate::file_script(&ops)?;
        elevate::run(&auth, elevate::Job::Script(&script)).map(|_| ())
    })
    .await
}

/// PowerShell in `path` with a saved identity's network credentials.
#[tauri::command]
async fn open_terminal_as(path: String, identity: String) -> Res<()> {
    blocking(move || {
        let who = identity::find(&identity).ok_or("That identity was removed.")?;
        let (_, password) = identity::vault::read(&identity::target(&identity))?;
        terminal::as_identity(&path, &who.qualified(), &password, &who.name)
    })
    .await
}

/* ---------- changing files ---------- */

fn op_rename(path: String, new_name: String) -> Res<String> {
    check_name(&new_name)?;
    let new_name = new_name.trim().to_string();
    let p = PathBuf::from(&path);
    let parent = p.parent().ok_or("A drive can't be renamed here.")?;
    let target = parent.join(&new_name);
    if target.exists() && !same_path(&target, &p) {
        return Err(format!("There is already an item named \"{new_name}\" in this folder."));
    }
    fs::rename(&p, &target).map_err(friendly)?;
    Ok(lossy(&target))
}

fn op_create_folder(parent: String, name: String) -> Res<String> {
    check_name(&name)?;
    let target = unique_path(Path::new(&parent), name.trim(), true, false);
    fs::create_dir(&target).map_err(friendly)?;
    Ok(lossy(&target))
}

fn op_create_file(parent: String, name: String) -> Res<String> {
    check_name(&name)?;
    let target = unique_path(Path::new(&parent), name.trim(), false, false);
    fs::OpenOptions::new().write(true).create_new(true).open(&target).map_err(friendly)?;
    Ok(lossy(&target))
}

/// Moves items to the Recycle Bin; fails with a message that names what stayed and why.
#[tauri::command]
async fn trash_items(paths: Vec<String>) -> Res<()> {
    blocking(move || recycled(&paths)).await
}

/// Whether something in this folder would go to a Recycle Bin when it's deleted or replaced.
#[tauri::command]
async fn folder_has_bin(path: String) -> Res<bool> {
    blocking(move || Ok(recycle::has_bin(&Path::new(&path).join("x")))).await
}

fn recycled(paths: &[String]) -> Res<()> {
    let left = recycle::recycle(paths);
    if left.is_empty() { Ok(()) } else { Err(recycle::message(&left)) }
}

/// Same, but returns what stayed and why, so the window can say which program has it open.
#[tauri::command]
async fn trash_try(paths: Vec<String>) -> Res<Vec<recycle::Left>> {
    blocking(move || Ok(recycle::recycle(&paths))).await
}

/// Names of the programs that have each of these files open.
#[tauri::command]
async fn programs_using(paths: Vec<String>) -> Res<Vec<Vec<String>>> {
    blocking(move || Ok(paths.iter().map(|p| recycle::programs(p)).collect())).await
}

fn op_delete(paths: Vec<String>) -> Res<()> {
    let fails = forcedel::delete(&paths);
    match fails.first() {
        None => Ok(()),
        Some(f) => Err(format!("Couldn't delete “{}”: {}{}", f.path, f.reason, if fails.len() > 1 { format!(" (and {} more)", fails.len() - 1) } else { String::new() })),
    }
}

/// Deletes permanently, as far as Windows allows (long paths, odd names, read-only), and lists what stayed.
#[tauri::command]
async fn delete_force(paths: Vec<String>) -> Res<Vec<forcedel::Failure>> {
    blocking(move || Ok(forcedel::delete(&paths))).await
}

fn op_copy(paths: Vec<String>, dest: String) -> Res<Vec<String>> {
    {
        let d = PathBuf::from(&dest);
        let mut out = Vec::new();
        for src in &paths {
            let s = PathBuf::from(src);
            let name = name_of(&s)?;
            if is_within(&d, &s) {
                return Err(format!("\"{name}\" can't be copied into itself."));
            }
            let target = unique_path(&d, &name, s.is_dir(), true);
            copy_rec(&s, &target).map_err(friendly)?;
            out.push(lossy(&target));
        }
        Ok(out)
    }
}

fn op_move(paths: Vec<String>, dest: String) -> Res<Vec<String>> {
    {
        let d = PathBuf::from(&dest);
        let mut out = Vec::new();
        for src in &paths {
            let s = PathBuf::from(src);
            let name = name_of(&s)?;
            if s.parent().map(|p| same_path(p, &d)).unwrap_or(false) {
                out.push(src.clone());
                continue;
            }
            if is_within(&d, &s) {
                return Err(format!("\"{name}\" can't be moved into itself."));
            }
            let target = unique_path(&d, &name, s.is_dir(), false);
            match fs::rename(&s, &target) {
                Ok(()) => {}
                Err(e) if e.raw_os_error() == Some(17) || e.kind() == io::ErrorKind::CrossesDevices => {
                    copy_rec(&s, &target).map_err(friendly)?;
                    remove_any(&s).map_err(friendly)?;
                }
                Err(e) => return Err(friendly(e)),
            }
            out.push(lossy(&target));
        }
        Ok(out)
    }
}

/* ---------- undo ---------- */

/// Moves items back where they came from (undo of a move, and redo). Each pair is (where it is now, where it goes).
fn op_move_back(pairs: &[(String, String)]) -> Res<()> {
    for (now, to) in pairs {
        let (s, t) = (PathBuf::from(now), PathBuf::from(to));
        if !s.exists() {
            return Err(format!("“{}” is no longer there.", s.display()));
        }
        if t.exists() {
            return Err(format!("There is already an item at {}.", t.display()));
        }
        if let Some(p) = t.parent() {
            fs::create_dir_all(p).map_err(friendly)?;
        }
        match fs::rename(&s, &t) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(17) || e.kind() == io::ErrorKind::CrossesDevices => {
                copy_rec(&s, &t).map_err(friendly)?;
                remove_any(&s).map_err(friendly)?;
            }
            Err(e) => return Err(friendly(e)),
        }
    }
    Ok(())
}

#[tauri::command]
async fn move_back(pairs: Vec<(String, String)>) -> Res<()> {
    blocking(move || op_move_back(&pairs)).await
}

/// Restores items from the Recycle Bin by their original path: for each path, the newest item deleted after
/// `since` (ms). Returns the paths it couldn't find there.
#[tauri::command]
async fn trash_restore_paths(paths: Vec<String>, since: f64, exclude: Option<Vec<String>>) -> Res<Vec<String>> {
    let exclude = exclude.unwrap_or_default();
    #[cfg(windows)]
    {
        blocking(move || {
            let all = trash::os_limited::list().map_err(|e| e.to_string())?;
            let mut pick = Vec::new();
            let mut missing = Vec::new();
            for p in &paths {
                let best = all
                    .iter()
                    .filter(|it| !exclude.contains(&Path::new(&it.id).to_string_lossy().into_owned()))
                    .filter(|it| it.time_deleted as f64 * 1000.0 >= since - 5000.0 && same_path(&it.original_parent.join(&it.name), Path::new(p)))
                    .max_by_key(|it| it.time_deleted);
                match best {
                    Some(it) if !pick.iter().any(|x: &trash::TrashItem| x.id == it.id) => pick.push(it.clone()),
                    _ => missing.push(p.clone()),
                }
            }
            for p in &paths {
                if Path::new(p).exists() && !missing.contains(p) {
                    return Err(format!("There is already an item at {p}."));
                }
            }
            if !pick.is_empty() {
                trash::os_limited::restore_all(pick).map_err(|e| format!("Couldn't restore: {e}"))?;
            }
            Ok(missing)
        })
        .await
    }
    #[cfg(not(windows))]
    {
        let _ = (since, exclude);
        Ok(paths)
    }
}

/// Moves items to the Recycle Bin and returns the Recycle Bin ids they got, so undo can restore exactly those.
#[tauri::command]
async fn trash_items_ids(paths: Vec<String>) -> Res<Vec<String>> {
    blocking(move || {
        #[cfg(windows)]
        let before: std::collections::HashSet<_> = trash::os_limited::list().map_err(|e| e.to_string())?.into_iter().map(|it| it.id).collect();
        recycled(&paths)?;
        #[cfg(windows)]
        {
            Ok(trash::os_limited::list()
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|it| !before.contains(&it.id) && paths.iter().any(|p| same_path(&it.original_parent.join(&it.name), Path::new(p))))
                .map(|it| Path::new(&it.id).to_string_lossy().into_owned())
                .collect())
        }
        #[cfg(not(windows))]
        Ok(Vec::new())
    })
    .await
}

/* ---------- inspecting ---------- */

fn op_read_text(path: String) -> Res<Option<String>> {
    {
        let mut buf = Vec::new();
        match fs::File::open(&path) {
            Ok(f) => {
                f.take(64 * 1024).read_to_end(&mut buf).map_err(friendly)?;
            }
            Err(e) => match archive::split(&path) {
                Some((zip, inner)) => buf = archive::read_head(&zip, &inner, 64 * 1024)?,
                None => return Err(friendly(e)),
            },
        }
        if buf.iter().take(8000).any(|&b| b == 0) {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
    }
}

fn op_folder_size(path: String) -> Res<FolderSize> {
    {
        let start = Instant::now();
        let mut r = FolderSize { size: 0, files: 0, folders: 0, partial: false };
        let mut stack = vec![PathBuf::from(&path)];
        while let Some(dir) = stack.pop() {
            if start.elapsed() > Duration::from_secs(20) {
                r.partial = true;
                break;
            }
            let Ok(rd) = fs::read_dir(&dir) else {
                r.partial = true;
                continue;
            };
            for e in rd.flatten() {
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    r.folders += 1;
                    stack.push(e.path());
                } else if let Ok(md) = e.metadata() {
                    r.files += 1;
                    r.size += md.len();
                }
            }
        }
        Ok(r)
    }
}

/// Search by name in one go, for tabs with a saved identity and the pane you aren't in: at most 1,000 items and
/// 8 seconds. The open tab uses `name_search`, which shows results along the way.
fn op_search(root: String, query: String, show_hidden: bool) -> Res<Vec<Entry>> {
    let o = tools::names::Options { root: &root, query: &query, show_hidden, max: 1000, time: Some(Duration::from_secs(8)) };
    let mut out = Vec::new();
    tools::names::search(&o, &std::sync::atomic::AtomicBool::new(false), &mut |_, _| {}, &mut |found| out.extend(found));
    Ok(out)
}

/// Copies a file to a private temporary folder so it can be opened by its app as you, even when only
/// a saved identity can read the original. The copy is read-only, so edits aren't lost by surprise.
fn op_fetch_temp(path: String) -> Res<String> {
    let src = PathBuf::from(&path);
    let name = name_of(&src)?;
    if src.is_dir() {
        return Err("Folders under a saved identity can't be opened outside Files.".into());
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join("Files").join("Opened").join(format!("{stamp:x}"));
    fs::create_dir_all(&dir).map_err(friendly)?;
    let target = dir.join(&name);
    fs::copy(&src, &target).map_err(friendly)?;
    if let Ok(md) = fs::metadata(&target) {
        let mut perm = md.permissions();
        perm.set_readonly(true);
        let _ = fs::set_permissions(&target, perm);
    }
    Ok(lossy(&target))
}

/* ---------- routing: run here, or as a saved identity in its helper process ---------- */

fn to_json<T: Serialize>(r: Res<T>) -> Res<Value> {
    r.and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
}

/// Runs one file operation in this process. The identity helper (`broker.rs`) calls this too.
pub fn exec_op(op: &str, a: &Value) -> Res<Value> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).map(String::from).ok_or_else(|| format!("Missing {k}."));
    let list = |k: &str| -> Res<Vec<String>> {
        serde_json::from_value(a.get(k).cloned().unwrap_or(Value::Null)).map_err(|_| format!("Missing {k}."))
    };
    match op {
        "list_dir" => to_json(op_list_dir(&s("path")?)),
        "stat_many" => to_json(Ok(op_stat_many(&list("paths")?))),
        "rename_item" => to_json(op_rename(s("path")?, s("new_name")?)),
        "create_folder" => to_json(op_create_folder(s("parent")?, s("name")?)),
        "create_file" => to_json(op_create_file(s("parent")?, s("name")?)),
        "delete_items" => to_json(op_delete(list("paths")?)),
        "copy_items" => to_json(op_copy(list("paths")?, s("dest")?)),
        "move_items" => to_json(op_move(list("paths")?, s("dest")?)),
        "read_text" => to_json(op_read_text(s("path")?)),
        "folder_size" => to_json(op_folder_size(s("path")?)),
        "search" => to_json(op_search(s("root")?, s("query")?, a.get("show_hidden").and_then(Value::as_bool).unwrap_or(false))),
        "fetch_temp" => to_json(op_fetch_temp(s("path")?)),
        _ => Err(format!("Unknown operation {op}.")),
    }
}

// Tool jobs and size map scans inside an identity helper (the window keeps its own as Tauri state).
static TOOL_JOBS: std::sync::LazyLock<tools::jobs::Jobs> = std::sync::LazyLock::new(Default::default);
static TOOL_SCANS: std::sync::LazyLock<tools::sizemap::Scans> = std::sync::LazyLock::new(Default::default);

pub fn cancel_tool(job: u64) {
    TOOL_JOBS.cancel(job);
}

/// The tools, run by an identity helper for a tab with a saved identity (see broker.rs and `tool_as`).
/// `a` holds the arguments as the window sends them; events go to `emit`.
pub fn exec_tool(op: &str, a: &Value, emit: &tools::jobs::Emit) -> Res<Value> {
    use tools::jobs::Reporter;
    fn arg<T: serde::de::DeserializeOwned>(a: &Value, k: &str) -> Res<T> {
        serde_json::from_value(a.get(k).cloned().unwrap_or(Value::Null)).map_err(|e| format!("Bad {k}: {e}"))
    }
    let s = |k: &str| arg::<String>(a, k);
    let job = a.get("job").and_then(Value::as_u64).unwrap_or(0);
    let run = |f: &dyn Fn(&std::sync::atomic::AtomicBool, &mut Reporter) -> Res<Value>| {
        let flag = TOOL_JOBS.start(job);
        let r = f(&flag, &mut Reporter::to(Some(emit.clone()), job));
        TOOL_JOBS.finish(job);
        r
    };
    let scan = || TOOL_SCANS.get(job);
    match op {
        "tool_hash" => run(&|f, r| to_json(tools::hash::hash_file(&s("path")?, &arg::<Vec<String>>(a, "algos")?, f, r))),
        "tool_signature" => to_json(tools::hash::signature(&s("path")?)),
        "tool_sizemap_scan" => run(&|f, r| {
            let scan = tools::sizemap::scan(&s("path")?, f, r)?;
            let sum = scan.summary();
            TOOL_SCANS.put(job, scan);
            to_json(Ok(sum))
        }),
        "tool_sizemap_children" => to_json(scan()?.lock().unwrap_or_else(|e| e.into_inner()).children(&s("path")?)),
        "tool_sizemap_top" => to_json(Ok(scan()?.lock().unwrap_or_else(|e| e.into_inner()).top())),
        "tool_sizemap_stats" => to_json(Ok(scan()?.lock().unwrap_or_else(|e| e.into_inner()).stats())),
        "tool_sizemap_map" => to_json(scan()?.lock().unwrap_or_else(|e| e.into_inner()).map(&s("path")?, arg(a, "depth")?)),
        "tool_sizemap_forget" => {
            let scan = scan()?;
            let mut sc = scan.lock().unwrap_or_else(|e| e.into_inner());
            sc.forget(&s("path")?, arg(a, "size")?, arg(a, "files")?, arg(a, "dir")?);
            to_json(Ok(sc.summary()))
        }
        "tool_sizemap_close" => {
            TOOL_SCANS.drop_scan(job);
            Ok(Value::Null)
        }
        "tool_image_convert" => run(&|f, r| to_json(Ok(tools::image::convert_all(&arg::<Vec<String>>(a, "files")?, &arg(a, "options")?, f, r)))),
        "tool_who_locks" => to_json(tools::locks::who_locks(&s("path")?)),
        "tool_end_process" => to_json(tools::locks::end_process(arg(a, "pid")?, &s("started")?)),
        "tool_rename_many" => to_json(tools::rename::rename_many(&arg::<Vec<tools::rename::Pair>>(a, "pairs")?)),
        "tool_dupes_scan" => run(&|f, r| to_json(tools::dupes::find(&s("path")?, arg(a, "minSize")?, arg(a, "includeCloud")?, f, r))),
        "tool_longpaths" => run(&|f, r| to_json(tools::longpaths::scan(&s("path")?, &s("dest")?, f, r))),
        "tool_compare" => run(&|f, r| to_json(tools::compare::compare(&s("left")?, &s("right")?, arg(a, "recursive")?, arg(a, "byContent")?, f, r))),
        "tool_compare_copy" => to_json(tools::compare::copy_steps(&arg::<Vec<tools::compare::CopyStep>>(a, "steps")?)),
        "tool_acl" => to_json(tools::acl::read(&s("path")?)),
        "tool_robocopy" => run(&|f, r| to_json(tools::robocopy::run(&arg(a, "options")?, f, r))),
        "robojobs_run" => run(&|f, r| to_json(tools::robojobs::run(&s("id")?, "list", f, r))),
        "attrs_info" => to_json(Ok(tools::attrs::info(&arg::<Vec<String>>(a, "paths")?))),
        "attrs_apply" => to_json(Ok(tools::attrs::apply(&arg::<Vec<tools::attrs::Change>>(a, "changes")?))),
        "grep_search" => run(&|f, r| {
            let hits = |h: Vec<tools::grep::Hit>| emit("grep-hits", json!({"job": job, "hits": h}));
            to_json(tools::grep::search(&arg(a, "options")?, f, &mut |n, folder| r.report(n, 0, folder), &mut |h| hits(h)))
        }),
        "name_search" => run(&|f, r| {
            let (root, query) = (s("root")?, s("query")?);
            let o = tools::names::Options { root: &root, query: &query, show_hidden: arg(a, "showHidden")?, max: 5000, time: None };
            to_json(Ok(tools::names::search(&o, f, &mut |n, folder| r.report(n, 0, folder), &mut |h| emit("name-hits", json!({"job": job, "hits": h})))))
        }),
        "git_status" => to_json(Ok(gitstat::status(&s("path")?))),
        "git_info" => to_json(gitops::info(&s("path")?)),
        "git_diff" => to_json(gitops::diff(&s("root")?, &s("path")?, arg(a, "staged")?)),
        "git_stage" => to_json(gitops::stage(&s("root")?, &arg::<Vec<String>>(a, "paths")?, arg(a, "on")?)),
        "git_discard" => to_json(gitops::discard(&s("root")?, &arg::<Vec<String>>(a, "paths")?)),
        "git_commit" => to_json(gitops::commit(&s("root")?, &s("message")?, arg(a, "all")?)),
        "git_sync" => to_json(gitops::sync(&s("root")?, &s("action")?)),
        "git_switch" => to_json(gitops::switch(&s("root")?, &s("branch")?, arg(a, "create")?)),
        "git_init" => to_json(gitops::init(&s("path")?)),
        "git_set_identity" => to_json(gitops::set_identity(&s("root")?, &s("name")?, &s("email")?)),
        "versions_list" => to_json(Ok(versions::list(&s("path")?))),
        "versions_origin" => to_json(Ok(versions::origin(&s("path")?))),
        "versions_compare" => to_json(Ok(versions::compare(&s("current")?, &s("version")?))),
        _ => Err(format!("Unknown operation {op}.")),
    }
}

/// Runs tool command `cmd` in the helper of saved identity `identity`, so it reaches the network as that identity.
#[tauri::command]
async fn tool_as(b: tauri::State<'_, Brokers>, identity: String, cmd: String, args: Value) -> Res<Value> {
    let b = b.inner().clone();
    blocking(move || b.call(&identity, &cmd, args)).await
}

/// Runs `op` in this process, or in the helper process of the given saved identity.
async fn routed<T: serde::de::DeserializeOwned + Send + 'static>(
    b: &Brokers,
    identity: Option<String>,
    op: &'static str,
    args: Value,
) -> Res<T> {
    let id = identity.filter(|i| !i.trim().is_empty());
    let b = b.clone();
    blocking(move || {
        let v = match id {
            Some(id) => b.call(&id, op, args)?,
            None => exec_op(op, &args)?,
        };
        serde_json::from_value(v).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn rename_item(b: tauri::State<'_, Brokers>, path: String, new_name: String, identity: Option<String>) -> Res<String> {
    routed(&b, identity, "rename_item", json!({ "path": path, "new_name": new_name })).await
}

#[tauri::command]
async fn create_folder(b: tauri::State<'_, Brokers>, parent: String, name: String, identity: Option<String>) -> Res<String> {
    routed(&b, identity, "create_folder", json!({ "parent": parent, "name": name })).await
}

#[tauri::command]
async fn create_file(b: tauri::State<'_, Brokers>, parent: String, name: String, identity: Option<String>) -> Res<String> {
    routed(&b, identity, "create_file", json!({ "parent": parent, "name": name })).await
}

#[tauri::command]
async fn delete_items(b: tauri::State<'_, Brokers>, paths: Vec<String>, identity: Option<String>) -> Res<()> {
    routed(&b, identity, "delete_items", json!({ "paths": paths })).await
}

#[tauri::command]
async fn copy_items(b: tauri::State<'_, Brokers>, paths: Vec<String>, dest: String, identity: Option<String>) -> Res<Vec<String>> {
    routed(&b, identity, "copy_items", json!({ "paths": paths, "dest": dest })).await
}

#[tauri::command]
async fn move_items(b: tauri::State<'_, Brokers>, paths: Vec<String>, dest: String, identity: Option<String>) -> Res<Vec<String>> {
    routed(&b, identity, "move_items", json!({ "paths": paths, "dest": dest })).await
}

#[tauri::command]
async fn read_text(b: tauri::State<'_, Brokers>, path: String, identity: Option<String>) -> Res<Option<String>> {
    routed(&b, identity, "read_text", json!({ "path": path })).await
}

#[tauri::command]
async fn folder_size(b: tauri::State<'_, Brokers>, path: String, identity: Option<String>) -> Res<FolderSize> {
    routed(&b, identity, "folder_size", json!({ "path": path })).await
}

#[tauri::command]
async fn search(b: tauri::State<'_, Brokers>, root: String, query: String, show_hidden: bool, identity: Option<String>) -> Res<Vec<Entry>> {
    routed(&b, identity, "search", json!({ "root": root, "query": query, "show_hidden": show_hidden })).await
}

/// Opens a file from a saved-identity tab: copies it to a temporary folder first, then opens the copy.
#[tauri::command]
async fn open_copy(b: tauri::State<'_, Brokers>, path: String, identity: Option<String>) -> Res<String> {
    let tmp: String = routed(&b, identity, "fetch_temp", json!({ "path": path })).await?;
    let t = tmp.clone();
    blocking(move || shell_open(&t)).await?;
    Ok(tmp)
}

/* ---------- saved identities ---------- */

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Identities {
    current: String,
    list: Vec<identity::Identity>,
}

#[tauri::command]
fn identity_list() -> Identities {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let current = match std::env::var("USERDOMAIN") {
        Ok(d) if !d.is_empty() => format!("{d}\\{user}"),
        _ => user,
    };
    Identities { current, list: identity::list() }
}

#[tauri::command]
async fn identity_save(
    b: tauri::State<'_, Brokers>,
    id: Option<String>,
    name: String,
    domain: String,
    user: String,
    password: Option<String>,
    color: String,
) -> Res<identity::Identity> {
    let saved = blocking(move || identity::save(id, &name, &domain, &user, password, &color)).await?;
    b.stop(&saved.id);
    Ok(saved)
}

#[tauri::command]
async fn identity_remove(b: tauri::State<'_, Brokers>, id: String) -> Res<()> {
    b.stop(&id);
    blocking(move || {
        identity::remove(&id)?;
        rdp::forget_identity(&id);
        Ok(())
    })
    .await
}

/* ---------- Remote desktop (src/rdp.rs) ---------- */

#[tauri::command]
fn rdp_list() -> Vec<rdp::Connection> {
    rdp::list()
}

#[tauri::command]
async fn rdp_save(conn: rdp::Connection, password: Option<String>) -> Res<rdp::Connection> {
    blocking(move || rdp::save(conn, password)).await
}

#[tauri::command]
async fn rdp_remove(sessions: tauri::State<'_, rdp::Sessions>, id: String, keys: Vec<String>) -> Res<()> {
    keys.iter().for_each(|k| sessions.close(k));
    blocking(move || rdp::remove(&id)).await
}

#[tauri::command]
async fn rdp_rename_folder(from: String, to: String) -> Res<()> {
    blocking(move || rdp::rename_folder(&from, &to)).await
}

/// Opens connection `id` in the tab `key`, over the part of the window `rect` (physical pixels).
#[tauri::command]
fn rdp_open(app: tauri::AppHandle, window: tauri::WebviewWindow, sessions: tauri::State<'_, rdp::Sessions>, key: String, id: String, rect: rdp::Rect, visible: bool) -> Res<()> {
    let parent = hwnd_of(&window)?;
    sessions.open(app, parent, &key, &id, rect, visible)
}

#[tauri::command]
fn rdp_place(sessions: tauri::State<'_, rdp::Sessions>, key: String, rect: rdp::Rect, visible: bool) -> Res<()> {
    sessions.place(&key, rect, visible)
}

#[tauri::command]
fn rdp_focus(sessions: tauri::State<'_, rdp::Sessions>, key: String) -> Res<()> {
    sessions.focus(&key)
}

#[tauri::command]
fn rdp_disconnect(sessions: tauri::State<'_, rdp::Sessions>, key: String) -> Res<()> {
    sessions.disconnect(&key)
}

#[tauri::command]
fn rdp_close(sessions: tauri::State<'_, rdp::Sessions>, key: String) {
    sessions.close(&key)
}

/* ---------- Tools (docs/TOOLS-PLAN.md) ---------- */

#[tauri::command]
fn tool_cancel(jobs: tauri::State<'_, tools::jobs::Jobs>, b: tauri::State<'_, Brokers>, job: u64) {
    jobs.cancel(job);
    b.cancel(job); // in case it runs as a saved identity
}

/// Tool 1: hashes of one file. `job` is chosen by the window so it can cancel and follow progress.
#[tauri::command]
async fn tool_hash(
    app: tauri::AppHandle,
    jobs: tauri::State<'_, tools::jobs::Jobs>,
    path: String,
    algos: Vec<String>,
    job: u64,
) -> Res<std::collections::BTreeMap<String, String>> {
    let jobs = jobs.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        tools::hash::hash_file(&path, &algos, &flag, &mut rep)
    })
    .await;
    jobs.finish(job);
    r
}

#[tauri::command]
async fn tool_signature(path: String) -> Res<tools::hash::Signature> {
    blocking(move || tools::hash::signature(&path)).await
}

/// Tool 2: scans a folder tree. The result stays in memory under `job` until `tool_sizemap_close`.
#[tauri::command]
async fn tool_sizemap_scan(
    app: tauri::AppHandle,
    jobs: tauri::State<'_, tools::jobs::Jobs>,
    scans: tauri::State<'_, tools::sizemap::Scans>,
    path: String,
    job: u64,
) -> Res<tools::sizemap::Summary> {
    let jobs = jobs.inner().clone();
    let scans = scans.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        let scan = tools::sizemap::scan(&path, &flag, &mut rep)?;
        let sum = scan.summary();
        scans.put(job, scan);
        Ok(sum)
    })
    .await;
    jobs.finish(job);
    r
}

#[tauri::command]
async fn tool_sizemap_children(scans: tauri::State<'_, tools::sizemap::Scans>, job: u64, path: String) -> Res<Vec<tools::sizemap::Item>> {
    let scans = scans.inner().clone();
    blocking(move || {
        let scan = scans.get(job)?;
        let s = scan.lock().unwrap_or_else(|e| e.into_inner());
        s.children(&path)
    })
    .await
}

#[tauri::command]
fn tool_sizemap_top(scans: tauri::State<'_, tools::sizemap::Scans>, job: u64) -> Res<Vec<tools::sizemap::TopFile>> {
    let scan = scans.get(job)?;
    let s = scan.lock().unwrap_or_else(|e| e.into_inner());
    Ok(s.top())
}

#[tauri::command]
fn tool_sizemap_stats(scans: tauri::State<'_, tools::sizemap::Scans>, job: u64) -> Res<tools::sizemap::Stats> {
    let scan = scans.get(job)?;
    let s = scan.lock().unwrap_or_else(|e| e.into_inner());
    Ok(s.stats())
}

#[tauri::command]
async fn tool_sizemap_map(scans: tauri::State<'_, tools::sizemap::Scans>, job: u64, path: String, depth: u32) -> Res<tools::sizemap::MapNode> {
    let scans = scans.inner().clone();
    blocking(move || {
        let scan = scans.get(job)?;
        let s = scan.lock().unwrap_or_else(|e| e.into_inner());
        s.map(&path, depth)
    })
    .await
}

#[tauri::command]
fn tool_sizemap_forget(scans: tauri::State<'_, tools::sizemap::Scans>, job: u64, path: String, size: u64, files: u64, dir: bool) -> Res<tools::sizemap::Summary> {
    let scan = scans.get(job)?;
    let mut s = scan.lock().unwrap_or_else(|e| e.into_inner());
    s.forget(&path, size, files, dir);
    Ok(s.summary())
}

#[tauri::command]
fn tool_sizemap_close(scans: tauri::State<'_, tools::sizemap::Scans>, job: u64) {
    scans.drop_scan(job);
}

/// Tool 3: converts images. Each file gets its own result, so one bad file doesn't stop the batch.
#[tauri::command]
async fn tool_image_convert(
    app: tauri::AppHandle,
    jobs: tauri::State<'_, tools::jobs::Jobs>,
    files: Vec<String>,
    options: tools::image::Options,
    job: u64,
) -> Res<Vec<tools::image::Converted>> {
    let jobs = jobs.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        Ok(tools::image::convert_all(&files, &options, &flag, &mut rep))
    })
    .await;
    jobs.finish(job);
    r
}

/// Tool 4: programs that have a file (or files in a folder) open.
#[tauri::command]
async fn tool_who_locks(path: String) -> Res<Vec<tools::locks::Locker>> {
    blocking(move || tools::locks::who_locks(&path)).await
}

#[tauri::command]
async fn tool_end_process(pid: u32, started: String) -> Res<()> {
    blocking(move || tools::locks::end_process(pid, &started)).await
}

/// Tool 5: renames many items at once, all or nothing.
#[tauri::command]
async fn tool_rename_many(pairs: Vec<tools::rename::Pair>) -> Res<Vec<String>> {
    blocking(move || tools::rename::rename_many(&pairs)).await
}

/// Tool 6: finds identical files under a folder.
#[tauri::command]
async fn tool_dupes_scan(
    app: tauri::AppHandle,
    jobs: tauri::State<'_, tools::jobs::Jobs>,
    path: String,
    min_size: u64,
    include_cloud: bool,
    job: u64,
) -> Res<tools::dupes::DupResult> {
    let jobs = jobs.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        tools::dupes::find(&path, min_size, include_cloud, &flag, &mut rep)
    })
    .await;
    jobs.finish(job);
    r
}

/// Long path checker: paths over 260 characters (also in a destination) and names Windows tools trip over.
#[tauri::command]
async fn tool_longpaths(app: tauri::AppHandle, jobs: tauri::State<'_, tools::jobs::Jobs>, path: String, dest: String, job: u64) -> Res<tools::longpaths::Summary> {
    let jobs = jobs.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        tools::longpaths::scan(&path, &dest, &flag, &mut rep)
    })
    .await;
    jobs.finish(job);
    r
}

/// Tool 7: compares two folders.
#[tauri::command]
async fn tool_compare(
    app: tauri::AppHandle,
    jobs: tauri::State<'_, tools::jobs::Jobs>,
    left: String,
    right: String,
    recursive: bool,
    by_content: bool,
    job: u64,
) -> Res<Vec<tools::compare::Diff>> {
    let jobs = jobs.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        tools::compare::compare(&left, &right, recursive, by_content, &flag, &mut rep)
    })
    .await;
    jobs.finish(job);
    r
}

#[tauri::command]
async fn tool_compare_copy(steps: Vec<tools::compare::CopyStep>) -> Res<usize> {
    blocking(move || tools::compare::copy_steps(&steps)).await
}

/// Tool 8: owner and access rules of a file or folder.
#[tauri::command]
async fn tool_acl(path: String) -> Res<tools::acl::Acl> {
    blocking(move || tools::acl::read(&path)).await
}

/// Search inside files. Hits arrive as `grep-hits` events ({job, hits}), progress as `tool-progress`;
/// `tool_cancel` stops it.
#[tauri::command]
async fn grep_search(app: tauri::AppHandle, jobs: tauri::State<'_, tools::jobs::Jobs>, options: tools::grep::Options, job: u64) -> Res<tools::grep::Summary> {
    let jobs = jobs.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        use tauri::Emitter;
        let app2 = app.clone();
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        tools::grep::search(
            &options,
            &flag,
            &mut |n, folder| rep.report(n, 0, folder),
            &mut |hits| {
                let _ = app2.emit("grep-hits", json!({"job": job, "hits": hits}));
            },
        )
    })
    .await;
    jobs.finish(job);
    r
}

/// Search by name; sends what it finds along the way as `name-hits` events and stops on `tool_cancel`.
#[tauri::command]
async fn name_search(app: tauri::AppHandle, jobs: tauri::State<'_, tools::jobs::Jobs>, root: String, query: String, show_hidden: bool, job: u64) -> Res<tools::names::Summary> {
    let jobs = jobs.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        use tauri::Emitter;
        let app2 = app.clone();
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        let o = tools::names::Options { root: &root, query: &query, show_hidden, max: 5000, time: None };
        Ok(tools::names::search(&o, &flag, &mut |n, folder| rep.report(n, 0, folder), &mut |hits| {
            let _ = app2.emit("name-hits", json!({"job": job, "hits": hits}));
        }))
    })
    .await;
    jobs.finish(job);
    r
}

/// Git branch and item statuses for a folder in a Git repository (None outside one, or without Git).
#[tauri::command]
async fn git_status(path: String) -> Res<Option<gitstat::Status>> {
    blocking(move || Ok(gitstat::status(&path))).await
}

/// The Git window: repository state for a folder (None outside a repository).
#[tauri::command]
async fn git_info(path: String) -> Res<Option<gitops::Repo>> {
    blocking(move || gitops::info(&path)).await
}

#[tauri::command]
async fn git_diff(root: String, path: String, staged: bool) -> Res<String> {
    blocking(move || gitops::diff(&root, &path, staged)).await
}

#[tauri::command]
async fn git_stage(root: String, paths: Vec<String>, on: bool) -> Res<()> {
    blocking(move || gitops::stage(&root, &paths, on)).await
}

#[tauri::command]
async fn git_discard(root: String, paths: Vec<String>) -> Res<()> {
    blocking(move || gitops::discard(&root, &paths)).await
}

#[tauri::command]
async fn git_commit(root: String, message: String, all: bool) -> Res<String> {
    blocking(move || gitops::commit(&root, &message, all)).await
}

#[tauri::command]
async fn git_sync(root: String, action: String) -> Res<String> {
    blocking(move || gitops::sync(&root, &action)).await
}

#[tauri::command]
async fn git_switch(root: String, branch: String, create: bool) -> Res<()> {
    blocking(move || gitops::switch(&root, &branch, create)).await
}

#[tauri::command]
async fn git_init(path: String) -> Res<()> {
    blocking(move || gitops::init(&path)).await
}

#[tauri::command]
async fn git_set_identity(root: String, name: String, email: String) -> Res<()> {
    blocking(move || gitops::set_identity(&root, &name, &email)).await
}

/// Previous versions of a file or folder (server snapshots, local restore points). See src/versions.rs.
#[tauri::command]
async fn versions_list(path: String) -> Res<versions::Listing> {
    blocking(move || Ok(versions::list(&path))).await
}

/// If the path is inside a snapshot: the live path and when the snapshot was taken.
#[tauri::command]
async fn versions_origin(path: String) -> Res<Option<versions::Origin>> {
    blocking(move || Ok(versions::origin(&path))).await
}

#[tauri::command]
async fn versions_compare(current: String, version: String) -> Res<versions::Comparison> {
    blocking(move || Ok(versions::compare(&current, &version))).await
}

/// Local restore points: the remembered list (no admin).
#[tauri::command]
async fn versions_local() -> Res<versions::Scan> {
    blocking(|| Ok(versions::cached())).await
}

/// Local restore points as administrator: "scan", "create" (arg = drive) or "delete" (arg = id).
#[tauri::command]
async fn versions_admin(action: String, arg: Option<String>, auth: elevate::Auth) -> Res<versions::Scan> {
    blocking(move || {
        let a = match action.as_str() {
            "create" => versions::AdminAction::Create(arg.unwrap_or_default()),
            "delete" => versions::AdminAction::Delete(arg.unwrap_or_default()),
            _ => versions::AdminAction::Scan,
        };
        versions::admin(a, &auth)
    })
    .await
}

/// Encrypted notes on the network drive (see src/notes.rs).
#[tauri::command]
async fn notes_status() -> Res<notes::Status> {
    blocking(move || Ok(notes::location().map(|d| notes::status(&d)).unwrap_or_default())).await
}

/// Picks the notes folder. Works only the first time on this PC.
#[tauri::command]
async fn notes_set_location(dir: String) -> Res<String> {
    blocking(move || notes::set_location(&dir)).await
}

#[tauri::command]
fn notes_suggested() -> String {
    notes::SUGGESTED.to_string()
}

#[tauri::command]
async fn notes_setup(password: String, remember: bool) -> Res<String> {
    blocking(move || notes::setup(&notes::dir()?, &password, remember)).await
}

#[tauri::command]
async fn notes_unlock(password: Option<String>, recovery: Option<String>, remember: bool) -> Res<notes::Unlocked> {
    blocking(move || notes::unlock(&notes::dir()?, password.as_deref(), recovery.as_deref(), remember)).await
}

#[tauri::command]
async fn notes_save(json: String) -> Res<()> {
    blocking(move || notes::save(&json)).await
}

#[tauri::command]
async fn notes_verify(password: String) -> Res<()> {
    blocking(move || notes::verify(&password)).await
}

#[tauri::command]
async fn notes_touch() -> Res<()> {
    blocking(notes::touch).await
}

#[tauri::command]
fn notes_lock() {
    notes::lock();
}

#[tauri::command]
async fn notes_forget() -> Res<()> {
    blocking(move || {
        notes::forget(&notes::dir()?);
        Ok(())
    })
    .await
}

#[tauri::command]
async fn notes_change_password(password: String, remember: bool) -> Res<()> {
    blocking(move || notes::change_password(&password, remember)).await
}

/// Puts a secret on the clipboard, kept out of the clipboard history, and clears it after `seconds`
/// if it's still there.
#[tauri::command]
async fn clip_secret(text: String, seconds: u64) -> Res<()> {
    blocking(move || {
        notes::clip_secret(&text)?;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(seconds.clamp(5, 600)));
            notes::clip_clear_if(&text);
        });
        Ok(())
    })
    .await
}

/// Attributes, dates and photo taken dates of these items.
#[tauri::command]
async fn attrs_info(paths: Vec<String>) -> Res<Vec<tools::attrs::Info>> {
    blocking(move || Ok(tools::attrs::info(&paths))).await
}

/// Sets attributes and dates; returns what couldn't be changed.
#[tauri::command]
async fn attrs_apply(changes: Vec<tools::attrs::Change>) -> Res<Vec<tools::attrs::Failure>> {
    blocking(move || Ok(tools::attrs::apply(&changes))).await
}

/// Saved Robocopy jobs, with the next scheduled run.
#[tauri::command]
async fn robojobs_list() -> Res<Vec<tools::robojobs::SavedJob>> {
    blocking(|| Ok(tools::robojobs::list())).await
}

#[tauri::command]
async fn robojobs_save(job: tools::robojobs::SavedJob) -> Res<tools::robojobs::SavedJob> {
    blocking(move || tools::robojobs::save(job)).await
}

#[tauri::command]
async fn robojobs_delete(id: String) -> Res<()> {
    blocking(move || tools::robojobs::delete(&id)).await
}

#[tauri::command]
async fn robojobs_schedule(id: String, schedule: Option<tools::robojobs::Schedule>, auth: Option<elevate::Auth>) -> Res<tools::robojobs::SavedJob> {
    blocking(move || tools::robojobs::set_schedule(&id, schedule, auth.as_ref())).await
}

/// Runs a saved job from the list, with progress events and Stop like the Robocopy window.
#[tauri::command]
async fn robojobs_run(app: tauri::AppHandle, jobs: tauri::State<'_, tools::jobs::Jobs>, id: String, job: u64) -> Res<tools::robocopy::Summary> {
    let flag = jobs.start(job);
    let jobs2 = jobs.inner().clone();
    let r = blocking(move || {
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        tools::robojobs::run(&id, "list", &flag, &mut rep)
    })
    .await;
    jobs2.finish(job);
    r
}

/// Copy or move with Robocopy: the command lines for these options (shown live in the window).
#[tauri::command]
async fn tool_robocopy_plan(options: tools::robocopy::Options) -> Res<Vec<tools::robocopy::Step>> {
    blocking(move || tools::robocopy::plan(&options)).await
}

/// Runs Robocopy for these options, with progress events and Stop.
#[tauri::command]
async fn tool_robocopy(app: tauri::AppHandle, jobs: tauri::State<'_, tools::jobs::Jobs>, options: tools::robocopy::Options, job: u64) -> Res<tools::robocopy::Summary> {
    let jobs = jobs.inner().clone();
    let flag = jobs.start(job);
    let r = blocking(move || {
        let mut rep = tools::jobs::Reporter::new(Some(app), job);
        tools::robocopy::run(&options, &flag, &mut rep)
    })
    .await;
    jobs.finish(job);
    r
}

/// Windows' folder picker, on top of this window.
#[tauri::command]
async fn pick_folder(window: tauri::WebviewWindow, start: Option<String>, title: Option<String>) -> Res<Option<String>> {
    let owner = hwnd_of(&window)?;
    blocking(move || shell::pick_folder(owner, start.as_deref(), title.as_deref().unwrap_or("Choose a folder"))).await
}

/* ---------- Recycle Bin ---------- */


#[cfg(windows)]
fn trash_find(ids: &[String]) -> Res<Vec<trash::TrashItem>> {
    let all = trash::os_limited::list().map_err(|e| e.to_string())?;
    Ok(all
        .into_iter()
        .filter(|it| ids.is_empty() || ids.contains(&Path::new(&it.id).to_string_lossy().into_owned()))
        .collect())
}

#[tauri::command]
async fn trash_list() -> Res<Vec<TrashEntry>> {
    #[cfg(windows)]
    {
        blocking(|| {
            Ok(trash_find(&[])?
                .into_iter()
                .map(|it| TrashEntry {
                    id: Path::new(&it.id).to_string_lossy().into_owned(),
                    name: Path::new(&it.name).to_string_lossy().into_owned(),
                    original: lossy(&it.original_parent),
                    deleted: it.time_deleted as f64 * 1000.0,
                })
                .collect())
        })
        .await
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

#[tauri::command]
async fn trash_restore(ids: Vec<String>) -> Res<()> {
    #[cfg(windows)]
    {
        blocking(move || {
            if ids.is_empty() {
                return Ok(());
            }
            let items = trash_find(&ids)?;
            trash::os_limited::restore_all(items).map_err(|e| format!("Couldn't restore: {e}"))
        })
        .await
    }
    #[cfg(not(windows))]
    {
        let _ = ids;
        Ok(())
    }
}

/// Permanently removes the given Recycle Bin items, or everything when `ids` is empty.
#[tauri::command]
async fn trash_purge(ids: Vec<String>) -> Res<()> {
    #[cfg(windows)]
    {
        blocking(move || {
            let items = trash_find(&ids)?;
            if items.is_empty() {
                return Ok(());
            }
            trash::os_limited::purge_all(items).map_err(|e| format!("Couldn't delete: {e}"))
        })
        .await
    }
    #[cfg(not(windows))]
    {
        let _ = ids;
        Ok(())
    }
}

/* ---------- Windows clipboard (files), so copy/paste works with Explorer ---------- */

#[cfg(windows)]
mod winclip {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
    use windows_sys::Win32::UI::Shell::DragQueryFileW;

    const CF_HDROP: u32 = 15;
    const DROPEFFECT_COPY: u32 = 1;
    const DROPEFFECT_MOVE: u32 = 2;
    const DROPEFFECT_LINK: u32 = 4;

    fn open() -> Result<(), String> {
        for _ in 0..15 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        Err("The clipboard is busy in another app. Try again.".into())
    }

    fn drop_effect_format() -> u32 {
        let w = super::wide("Preferred DropEffect");
        unsafe { RegisterClipboardFormatW(w.as_ptr()) }
    }

    pub fn set_files(paths: &[String], cut: bool) -> Result<(), String> {
        // CF_HDROP = DROPFILES header (20 bytes) + NUL-separated UTF-16 paths + final NUL.
        let mut chars: Vec<u16> = Vec::new();
        for p in paths {
            chars.extend(p.encode_utf16());
            chars.push(0);
        }
        chars.push(0);
        const HEADER: usize = 20;
        open()?;
        let result = unsafe {
            EmptyClipboard();
            let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, HEADER + chars.len() * 2);
            if h.is_null() {
                Err("Not enough memory to copy.".to_string())
            } else {
                let base = GlobalLock(h) as *mut u8;
                let header = base as *mut u32;
                *header = HEADER as u32; // pFiles: offset of the file list
                *header.add(4) = 1; // fWide: paths are UTF-16
                std::ptr::copy_nonoverlapping(chars.as_ptr() as *const u8, base.add(HEADER), chars.len() * 2);
                GlobalUnlock(h);
                if SetClipboardData(CF_HDROP, h).is_null() {
                    Err("Couldn't put the files on the clipboard.".to_string())
                } else {
                    let e = GlobalAlloc(GMEM_MOVEABLE, 4);
                    if !e.is_null() {
                        let p = GlobalLock(e) as *mut u32;
                        *p = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };
                        GlobalUnlock(e);
                        SetClipboardData(drop_effect_format(), e);
                    }
                    Ok(())
                }
            }
        };
        unsafe { CloseClipboard() };
        result
    }

    pub fn get_files() -> Result<(Vec<String>, bool), String> {
        if unsafe { IsClipboardFormatAvailable(CF_HDROP) } == 0 {
            return Ok((Vec::new(), false));
        }
        open()?;
        let result = unsafe {
            let mut out = Vec::new();
            let h = GetClipboardData(CF_HDROP);
            if !h.is_null() {
                let n = DragQueryFileW(h, 0xFFFF_FFFF, std::ptr::null_mut(), 0);
                for i in 0..n {
                    let len = DragQueryFileW(h, i, std::ptr::null_mut(), 0);
                    let mut buf = vec![0u16; len as usize + 1];
                    DragQueryFileW(h, i, buf.as_mut_ptr(), len + 1);
                    out.push(String::from_utf16_lossy(&buf[..len as usize]));
                }
            }
            let mut cut = false;
            let eh = GetClipboardData(drop_effect_format());
            if !eh.is_null() {
                let p = GlobalLock(eh) as *const u32;
                if !p.is_null() {
                    cut = *p & DROPEFFECT_MOVE != 0 && *p & DROPEFFECT_COPY == 0;
                    GlobalUnlock(eh);
                }
            }
            (out, cut)
        };
        unsafe { CloseClipboard() };
        Ok(result)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipFiles {
    paths: Vec<String>,
    cut: bool,
}

#[tauri::command]
async fn clipboard_set(paths: Vec<String>, cut: bool) -> Res<()> {
    #[cfg(windows)]
    {
        blocking(move || winclip::set_files(&paths, cut)).await
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, cut);
        Ok(())
    }
}

#[tauri::command]
async fn clipboard_get() -> Res<ClipFiles> {
    #[cfg(windows)]
    {
        blocking(|| winclip::get_files().map(|(paths, cut)| ClipFiles { paths, cut })).await
    }
    #[cfg(not(windows))]
    {
        Ok(ClipFiles { paths: Vec::new(), cut: false })
    }
}

/* ---------- Shell integration ---------- */

#[tauri::command]
fn show_properties(path: String) -> Res<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::SHObjectProperties;
        const SHOP_FILEPATH: u32 = 2;
        let w = wide(&path);
        let ok = unsafe { SHObjectProperties(std::ptr::null_mut(), SHOP_FILEPATH, w.as_ptr(), std::ptr::null()) };
        if ok == 0 {
            return Err("Windows couldn't show properties for this item.".into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("Properties are only available on Windows.".into())
    }
}

#[tauri::command]
fn open_with(path: String) -> Res<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("rundll32.exe")
            .raw_arg(format!("shell32.dll,OpenAs_RunDLL {path}"))
            .spawn()
            .map(|_| ())
            .map_err(friendly)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("Open with is only available on Windows.".into())
    }
}

#[tauri::command]
fn show_in_explorer(path: String) -> Res<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{path}\""))
            .spawn()
            .map(|_| ())
            .map_err(friendly)
    }
    #[cfg(not(windows))]
    {
        open::that_detached(Path::new(&path).parent().unwrap_or(Path::new("/"))).map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn new_window() -> Res<()> {
    let exe = std::env::current_exe().map_err(friendly)?;
    // Its own process, so it skips the "one Files" check that would hand it back to this one.
    std::process::Command::new(exe).arg("--new-window").spawn().map(|_| ()).map_err(friendly)
}

/* ---------- Copy queue ---------- */

#[tauri::command]
fn queue_add(app: tauri::AppHandle, q: tauri::State<'_, queue::Queue>, paths: Vec<String>, dest: String, copy: bool, kind: Option<String>, verify: Option<bool>) -> u64 {
    q.set_app(app);
    let kind = kind.unwrap_or_else(|| if copy { "copy" } else { "move" }.into());
    q.add_with(paths, dest, &kind, verify.unwrap_or(false))
}

/// Copies or moves what Windows refused in that job, as administrator.
#[tauri::command]
async fn queue_admin(q: tauri::State<'_, queue::Queue>, id: u64, auth: elevate::Auth) -> Res<u64> {
    let (pairs, copy) = q.denied(id).ok_or("That copy is gone.")?;
    let n = pairs.len() as u64;
    let ops: Vec<elevate::FileOp> = pairs.into_iter().map(|(from, to)| if copy { elevate::FileOp::Copy { from, to } } else { elevate::FileOp::Move { from, to } }).collect();
    blocking(move || elevate::run(&auth, elevate::Job::Script(&elevate::file_script(&ops)?))).await?;
    q.denied_done(id);
    Ok(n)
}

/// Tries again what was open in a program when that job ran. Returns the new job, or None if there is nothing to try.
#[tauri::command]
fn queue_retry(app: tauri::AppHandle, q: tauri::State<'_, queue::Queue>, id: u64) -> Option<u64> {
    q.set_app(app);
    q.retry(id)
}

#[tauri::command]
fn queue_list(q: tauri::State<'_, queue::Queue>) -> Vec<queue::Job> {
    q.list()
}

#[tauri::command]
fn queue_pause(q: tauri::State<'_, queue::Queue>, id: u64, pause: bool) {
    q.pause(id, pause)
}

#[tauri::command]
fn queue_cancel(q: tauri::State<'_, queue::Queue>, id: u64) {
    q.cancel(id)
}

#[tauri::command]
fn queue_resolve(q: tauri::State<'_, queue::Queue>, id: u64, choice: queue::Choice, all: bool) {
    q.resolve(id, choice, all)
}

#[tauri::command]
fn queue_clear(q: tauri::State<'_, queue::Queue>, id: Option<u64>) {
    q.clear(id)
}

/* ---------- Files as the default file manager ---------- */

/// The paths files.exe was started with, handed to the window once.
struct StartRequest(std::sync::Mutex<Option<default_fm::OpenRequest>>);

#[tauri::command]
fn startup_request(state: tauri::State<'_, StartRequest>) -> Option<default_fm::OpenRequest> {
    state.0.lock().ok().and_then(|mut r| r.take())
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct OpenEvent {
    window: String,
    paths: Vec<String>,
    select: Option<String>,
}

/// Another start of files.exe (a folder double-clicked, Win+E): open it in the window used last.
fn open_in_running(app: &tauri::AppHandle, argv: Vec<String>, cwd: String) {
    use tauri::{Emitter, Manager};
    let req = default_fm::parse_args(&argv, Path::new(&cwd));
    if let Some(e) = req.explorer {
        return default_fm::run_explorer(&e);
    }
    let wins = app.webview_windows();
    let Some(w) = wins.values().find(|w| w.is_focused().unwrap_or(false)).or_else(|| wins.get("main")).or_else(|| wins.values().next()).cloned() else { return };
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
    let _ = app.emit("open-request", OpenEvent { window: w.label().to_string(), paths: req.paths, select: req.select });
}

#[tauri::command]
fn default_fm_status() -> default_fm::Status {
    default_fm::status()
}

#[tauri::command]
async fn default_fm_set(on: bool) -> Res<default_fm::Status> {
    blocking(move || if on { default_fm::enable() } else { default_fm::disable() }).await
}

/// "Open in File Explorer": starts Explorer itself, even when folders are set to open in Files.
#[tauri::command]
fn open_in_explorer(path: String) -> Res<()> {
    #[cfg(windows)]
    default_fm::run_explorer(&[path]);
    #[cfg(not(windows))]
    open::that_detached(&path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Hands a drag that left Files's window over to Windows, so files can be dropped in other apps.
#[tauri::command]
fn start_drag(window: tauri::WebviewWindow, paths: Vec<String>) -> Res<()> {
    use tauri::Emitter;
    paths.iter().try_for_each(|p| check_there(Path::new(p)))?;
    let w = window.clone();
    window
        .run_on_main_thread(move || {
            if let Err(e) = dragout::drag(paths.into_iter().map(PathBuf::from).collect()) {
                let _ = w.emit("drag-failed", format!("Couldn't drag this out: {e}"));
            }
        })
        .map_err(|e| e.to_string())
}

/* ---------- Live updates for the open folder ---------- */

struct Watch(std::sync::Mutex<Option<notify::RecommendedWatcher>>);

#[tauri::command]
fn watch_dir(app: tauri::AppHandle, state: tauri::State<'_, Watch>, path: Option<String>) -> Res<()> {
    use notify::Watcher;
    use tauri::Emitter;
    let mut slot = state.0.lock().map_err(|e| e.to_string())?;
    *slot = None;
    let Some(path) = path else { return Ok(()) };
    let reported = path.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            if !matches!(ev.kind, notify::EventKind::Access(_)) {
                let _ = app.emit("fs-changed", &reported);
            }
        }
    })
    .map_err(|e| e.to_string())?;
    // Some locations (e.g. empty DVD drives) can't be watched; that's not an error for the user.
    if watcher.watch(Path::new(&path), notify::RecursiveMode::NonRecursive).is_ok() {
        *slot = Some(watcher);
    }
    Ok(())
}

/* ---------- Explorer right-click menu ---------- */

struct ShellMenu(std::sync::Arc<shellmenu::Menus>);

fn hwnd_of(window: &tauri::WebviewWindow) -> Res<isize> {
    window.hwnd().map(|h| h.0 as isize).map_err(|e| e.to_string())
}

/// Builds the Windows right-click menu for `paths` (or the folder background) and returns its items.
#[tauri::command]
async fn shell_menu(window: tauri::WebviewWindow, state: tauri::State<'_, ShellMenu>, paths: Vec<String>, background: bool) -> Res<Vec<shell::ShellItem>> {
    let hwnd = hwnd_of(&window)?;
    let menus = state.0.clone();
    blocking(move || menus.menu(&paths, background, hwnd)).await
}

/// Where a .lnk shortcut points (used to open folder shortcuts inside Files).
#[tauri::command]
async fn resolve_link(path: String) -> Res<Option<String>> {
    blocking(move || shell::resolve_link(&path)).await
}

/// Runs an item from a menu built by `shell_menu`.
#[tauri::command]
async fn shell_invoke(window: tauri::WebviewWindow, state: tauri::State<'_, ShellMenu>, id: u32) -> Res<()> {
    let hwnd = hwnd_of(&window)?;
    let menus = state.0.clone();
    blocking(move || menus.invoke(id, hwnd)).await
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--robocopy-job" {
        // Started by Task Scheduler: run the saved job without a window, then quit.
        std::process::exit(tools::robojobs::run_headless(&args[2]));
    }
    #[cfg(windows)]
    if args.len() >= 2 && args[1] == "--rdp-host" {
        std::process::exit(rdp::serve());
    }
    if args.len() >= 2 && args[1] == "--menu-host" {
        std::process::exit(menuhost::serve());
    }
    if args.len() >= 3 && args[1] == "--broker" {
        std::process::exit(broker::serve(&args[2]));
    }
    if args.len() >= 5 && args[1] == "--thumb-test" {
        println!("{}", shell::thumb_test(&args[2], args[3].parse().unwrap_or(256), args[4] == "1"));
        return;
    }
    if args.len() >= 3 && args[1] == "--sizemap-test" {
        let t = Instant::now();
        let flag = std::sync::atomic::AtomicBool::new(false);
        match tools::sizemap::scan(&args[2], &flag, &mut tools::jobs::Reporter::new(None, 0)) {
            Ok(s) => {
                let m = s.summary();
                println!("size={} files={} dirs={} errors={} ms={}", m.size, m.files, m.dirs, m.errors, t.elapsed().as_millis());
            }
            Err(e) => println!("error: {e}"),
        }
        return;
    }
    // Turns "Use Files instead of File Explorer" on or off from a terminal: files.exe --default-fm on|off
    if args.len() >= 3 && args[1] == "--default-fm" {
        let r = if args[2] == "on" { default_fm::enable() } else { default_fm::disable() };
        match r {
            Ok(s) => println!("enabled={}", s.enabled),
            Err(e) => println!("error: {e}"),
        }
        return;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let request = default_fm::parse_args(&args, &cwd);
    if let Some(e) = &request.explorer {
        // Control Panel, shell: folders and the like: File Explorer shows those, not Files.
        default_fm::run_explorer(e);
        return;
    }
    let separate = args.iter().any(|a| a == "--new-window");
    let thumbs = shell::thumb_pool(4);
    let mut builder = tauri::Builder::default();
    if !separate {
        // Only one Files: a second start (a folder double-clicked, Win+E) opens in the running one.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, cwd| open_in_running(app, argv, cwd)));
    }
    builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(update::Pending::default())
        .manage(StartRequest(std::sync::Mutex::new(Some(request))))
        .manage(queue::Queue::default())
        .manage(Watch(std::sync::Mutex::new(None)))
        .manage(Brokers::default())
        .manage(rdp::Sessions::default())
        .manage(tools::jobs::Jobs::default())
        .manage(tools::sizemap::Scans::default())
        .manage(ShellMenu(std::sync::Arc::new(shellmenu::Menus::new(menuhost::host_menu, Default::default()))))
        // Thumbnails: <img src="http://thumb.localhost/<encoded path>?s=256">
        .register_asynchronous_uri_scheme_protocol("thumb", move |_ctx, request, responder| {
            let uri = request.uri();
            let path = shell::percent_decode(uri.path().trim_start_matches('/'));
            let query = uri.query().unwrap_or("");
            let size = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("s="))
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(256)
                .clamp(16, 1024);
            let icon = query.split('&').any(|kv| kv == "icon=1");
            let job = shell::ThumbJob {
                path,
                size,
                icon,
                done: Box::new(move |r| {
                    let resp = match r {
                        Ok(bytes) => tauri::http::Response::builder()
                            .status(200)
                            .header("Content-Type", "image/png")
                            .header("Cache-Control", "max-age=604800")
                            .header("Access-Control-Allow-Origin", "*")
                            .body(bytes),
                        Err(_) => tauri::http::Response::builder().status(404).body(Vec::new()),
                    };
                    if let Ok(resp) = resp {
                        responder.respond(resp);
                    }
                }),
            };
            let _ = thumbs.send(job);
        })
        // The window is made here rather than from tauri.conf.json ("create": false), so that its storage can move to the
        // settings folder the installer was given (Settings=).
        .setup(|app| {
            let conf = app.config().app.windows.iter().find(|w| w.label == "main").cloned().ok_or("No main window in tauri.conf.json")?;
            app.state::<Brokers>().set_app(app.handle().clone());
            // Previews may not read Files's own data, wherever Settings= put it (tauri.conf.json only knows the default place).
            use tauri::Manager;
            let _ = app.asset_protocol_scope().forbid_directory(install::data_dir(), true);
            let mut w = tauri::WebviewWindowBuilder::from_config(app.handle(), &conf)?;
            if let Some(d) = install::webview_dir() {
                w = w.data_directory(d);
            }
            w.build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            shell_menu,
            shell_invoke,
            resolve_link,
            clipboard_set,
            clipboard_get,
            show_properties,
            open_with,
            show_in_explorer,
            new_window,
            start_drag,
            watch_dir,
            list_dir,
            stat_many,
            places,
            drives,
            open_path,
            open_terminal,
            rename_item,
            create_folder,
            create_file,
            trash_items,
            folder_has_bin,
            trash_try,
            programs_using,
            delete_items,
            copy_items,
            move_items,
            read_text,
            folder_size,
            search,
            trash_list,
            trash_restore,
            trash_restore_paths,
            trash_items_ids,
            move_back,
            zip_temp,
            seven_zip_found,
            trash_purge,
            open_copy,
            identity_list,
            identity_save,
            identity_remove,
            rdp_list,
            rdp_save,
            rdp_remove,
            rdp_rename_folder,
            rdp_open,
            rdp_place,
            rdp_focus,
            rdp_disconnect,
            rdp_close,
            tool_cancel,
            tool_as,
            tool_longpaths,
            tool_hash,
            tool_signature,
            tool_sizemap_scan,
            tool_sizemap_children,
            tool_sizemap_top,
            tool_sizemap_stats,
            tool_sizemap_map,
            tool_sizemap_forget,
            tool_sizemap_close,
            tool_image_convert,
            tool_who_locks,
            tool_end_process,
            tool_rename_many,
            tool_dupes_scan,
            tool_compare,
            tool_compare_copy,
            tool_acl,
            tool_robocopy_plan,
            tool_robocopy,
            net_free_letters,
            net_map,
            net_unmap,
            grep_search,
            name_search,
            attrs_info,
            git_status,
            versions_list,
            versions_origin,
            versions_compare,
            versions_local,
            versions_admin,
            notes_status,
            notes_setup,
            notes_unlock,
            notes_save,
            notes_touch,
            notes_lock,
            notes_forget,
            notes_change_password,
            clip_secret,
            git_info,
            git_diff,
            git_stage,
            git_discard,
            git_commit,
            git_sync,
            git_switch,
            git_init,
            git_set_identity,
            attrs_apply,
            open_terminal_admin,
            admin_info,
            admin_files,
            open_terminal_as,
            delete_force,
            robojobs_list,
            robojobs_save,
            robojobs_delete,
            robojobs_schedule,
            robojobs_run,
            pick_folder,
            notes_set_location,
            notes_verify,
            notes_suggested,
            startup_request,
            default_fm_status,
            default_fm_set,
            open_in_explorer,
            queue_add,
            queue_retry,
            queue_admin,
            update::update_check,
            update::update_install,
            update::install_info,
            queue_list,
            queue_pause,
            queue_cancel,
            queue_resolve,
            queue_clear
        ])
        .run(tauri::generate_context!())
        .expect("error while running Files");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("files-list-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn list(d: &Path) -> std::collections::HashMap<String, Entry> {
        op_list_dir(&d.to_string_lossy()).unwrap().into_iter().map(|e| (e.name.clone(), e)).collect()
    }

    /// Windows' folder listing lags behind for a file that is still being written; the list must not.
    #[test]
    fn a_file_still_being_written_shows_its_real_size() {
        use std::io::Write;
        let d = temp("growing");
        for i in 0..CHECK_NEWEST + 100 {
            fs::write(d.join(format!("{i}.txt")), b"x").unwrap();
        }
        let mut f = fs::File::create(d.join("growing.bin")).unwrap();
        for n in 1..=3u64 {
            f.write_all(&[1u8; 100_000]).unwrap();
            assert_eq!(list(&d)["growing.bin"].size, n * 100_000);
        }
        drop(f);
        fs::remove_dir_all(&d).unwrap();
    }

    /// The fast listing says the same as looking every item up.
    #[test]
    fn listing_matches_looking_each_item_up() {
        let d = temp("same");
        fs::create_dir(d.join("folder")).unwrap();
        fs::write(d.join("folder").join("inside.txt"), b"12345").unwrap();
        for i in 0..CHECK_NEWEST + 100 {
            fs::write(d.join(format!("file {i}.txt")), vec![b'x'; i]).unwrap();
        }
        #[cfg(windows)]
        {
            fs::write(forcedel::verbatim(&d.join("dot.")), b"abc").unwrap();
            let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(d.join("junction")).arg(d.join("folder")).output().unwrap();
            assert!(made.status.success());
        }
        let got = list(&d);
        assert_eq!(got.len(), fs::read_dir(&d).unwrap().count());
        for (name, e) in &got {
            let want = make_entry(&d.join(name)).unwrap();
            assert_eq!(serde_json::to_value(e).unwrap(), serde_json::to_value(&want).unwrap(), "{name}");
        }
        #[cfg(windows)]
        {
            assert!(got["junction"].link && got["junction"].dir);
            assert_eq!(got["dot."].size, 3);
            let _ = fs::remove_dir(d.join("junction"));
        }
        let _ = fs::remove_dir_all(forcedel::verbatim(&d));
    }
}
