//! Previous versions, like Explorer's "Previous Versions" tab.
//!
//! Two Windows sources:
//! - **Server snapshots** on network shares and mapped drives (H:): the file server keeps them, and any user can
//!   list them (FSCTL_SRV_ENUMERATE_SNAPSHOTS) and open them as `H:\@GMT-2026.12.03-10.00.00\folder\file`.
//! - **Local restore points** (shadow copies) on this PC's own drives: listing, creating and deleting them needs
//!   admin, so that runs through one UAC prompt and the list is remembered in %LOCALAPPDATA%\Files\shadows.json.
//!   Reading files inside them works as you (`\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy3\folder\file`).
//!
//! For testing on a PC without either: FILES_TEST_SNAPSHOTS=`<live folder>|<folder with @GMT-… subfolders>`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    /// `@GMT-…` token or shadow copy id.
    pub id: String,
    /// When the snapshot was taken (ms since 1970, UTC).
    pub time: i64,
    /// The item as it was then.
    pub path: String,
    pub exists: bool,
    pub dir: bool,
    pub size: u64,
    pub modified: i64,
    /// Differs from the next newer version (or from the current item). Explorer only lists these.
    pub changed: bool,
    pub source: String,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    /// "server", "local" or "none".
    pub kind: String,
    pub versions: Vec<Version>,
    /// A local drive whose restore points haven't been looked up yet (needs admin once).
    pub needs_admin: bool,
    /// When the local restore point list was last read (ms), 0 if never.
    pub scanned: i64,
    pub current: Option<Stat>,
    /// What Files tried, for the Advanced panel ("H:\\ is a network drive; the server listed 0 snapshots").
    pub note: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Stat {
    pub dir: bool,
    pub size: u64,
    pub modified: i64,
}

fn stat(p: &Path) -> Option<Stat> {
    let m = std::fs::metadata(p).ok()?;
    let modified = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0);
    Some(Stat { dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, modified })
}

/// "@GMT-2026.12.03-10.00.00" → ms since 1970 (UTC).
pub fn gmt_time(token: &str) -> Option<i64> {
    let s = token.strip_prefix("@GMT-")?;
    let n: Vec<i64> = s.split(['.', '-']).map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let [y, mo, d, h, mi, se] = n[..] else { return None };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + se * 1000)
}

fn lower(s: &str) -> String {
    s.to_lowercase().replace('/', "\\")
}

/// Splits a path into its share root ("H:\" or "\\server\share\") and the rest.
fn split_root(p: &str) -> Option<(String, String)> {
    let p = p.replace('/', "\\");
    if let Some(rest) = p.strip_prefix("\\\\") {
        if rest.starts_with('?') || rest.starts_with('.') {
            return None;
        }
        let mut it = rest.splitn(3, '\\');
        let (srv, share) = (it.next()?, it.next()?);
        if srv.is_empty() || share.is_empty() {
            return None;
        }
        return Some((format!("\\\\{srv}\\{share}\\"), it.next().unwrap_or("").trim_end_matches('\\').to_string()));
    }
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return Some((format!("{}:\\", (b[0] as char).to_ascii_uppercase()), p[2..].trim_matches('\\').to_string()));
    }
    None
}

fn join(root: &str, rel: &str) -> String {
    if rel.is_empty() {
        root.to_string()
    } else {
        format!("{}\\{}", root.trim_end_matches('\\'), rel)
    }
}

/* ---------- Test snapshots ---------- */

fn test_roots() -> Option<(String, String)> {
    let v = std::env::var("FILES_TEST_SNAPSHOTS").ok()?;
    let (a, b) = v.split_once('|')?;
    Some((a.trim_end_matches('\\').to_string(), b.trim_end_matches('\\').to_string()))
}

/* ---------- Server snapshots ---------- */

#[cfg(windows)]
fn is_remote(root: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    root.starts_with("\\\\") || unsafe { GetDriveTypeW(crate::wide(root).as_ptr()) } == 4 // DRIVE_REMOTE
}

/// The @GMT tokens the file server has for the share `dir` is on. Any folder of the share works.
#[cfg(windows)]
fn server_tokens(dir: &str) -> Result<Vec<String>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_MORE_DATA, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, SYNCHRONIZE};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_SRV_ENUMERATE_SNAPSHOTS: u32 = 0x0014_4064;
    let h = unsafe {
        CreateFileW(crate::wide(dir).as_ptr(), FILE_LIST_DIRECTORY | SYNCHRONIZE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut())
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(format!("couldn't open {dir} (Windows error {})", unsafe { GetLastError() }));
    }
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
    // NumberOfSnapShots, NumberOfSnapShotsReturned, SnapShotArraySize, then the names. A short buffer may
    // report ERROR_MORE_DATA and still fill in the sizes, so start big and grow once if needed.
    let mut buf = vec![0u8; 64 * 1024];
    let mut result = Err(String::new());
    for _ in 0..2 {
        let mut got = 0u32;
        let ok = unsafe { DeviceIoControl(h, FSCTL_SRV_ENUMERATE_SNAPSHOTS, std::ptr::null(), 0, buf.as_mut_ptr() as _, buf.len() as u32, &mut got, std::ptr::null_mut()) } != 0;
        let e = if ok { 0 } else { unsafe { GetLastError() } };
        if !ok && e != ERROR_MORE_DATA {
            result = Err(format!("the server refused the snapshot list for {dir} (Windows error {e})"));
            break;
        }
        let (total, returned, size) = (u32_at(&buf, 0), u32_at(&buf, 4), u32_at(&buf, 8));
        if returned < total && 12 + size + 2 > buf.len() {
            buf = vec![0u8; 12 + size + 2];
            continue;
        }
        let w: Vec<u16> = buf[12..(12 + size).min(buf.len())].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        result = Ok(String::from_utf16_lossy(&w).split('\0').filter(|s| s.starts_with("@GMT-")).map(String::from).collect());
        break;
    }
    unsafe { CloseHandle(h) };
    result
}
#[cfg(not(windows))]
fn is_remote(root: &str) -> bool {
    root.starts_with("\\\\")
}
#[cfg(not(windows))]
fn server_tokens(_: &str) -> Result<Vec<String>, String> {
    Ok(Vec::new())
}

/* ---------- Local restore points (shadow copies) ---------- */

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Shadow {
    pub id: String,
    /// \\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN
    pub device: String,
    /// \\?\Volume{…}\
    pub volume: String,
    /// "C:\" (empty if the volume has no drive letter)
    #[serde(default)]
    pub drive: String,
    pub time: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Storage {
    pub volume: String,
    #[serde(default)]
    pub drive: String,
    pub used: u64,
    pub allocated: u64,
    pub max: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Scan {
    pub shadows: Vec<Shadow>,
    pub storage: Vec<Storage>,
    pub scanned: i64,
}

fn cache_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("Files").join("shadows.json"))
}

pub fn cached() -> Scan {
    cache_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Drive letter ("C:\") for each \\?\Volume{…}\ name.
#[cfg(windows)]
fn volume_letters() -> Vec<(String, String)> {
    use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, GetVolumeNameForVolumeMountPointW};
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i) as char);
        let mut buf = [0u16; 64];
        if unsafe { GetVolumeNameForVolumeMountPointW(crate::wide(&root).as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } != 0 {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
            out.push((String::from_utf16_lossy(&buf[..n]).to_lowercase(), root));
        }
    }
    out
}
#[cfg(not(windows))]
fn volume_letters() -> Vec<(String, String)> {
    Vec::new()
}

/// What the elevated PowerShell does before it lists the restore points.
pub enum AdminAction {
    Scan,
    Create(String),
    Delete(String),
}

/// Runs one elevated PowerShell (one UAC prompt): optionally creates or deletes a restore point, then lists all of
/// them and the space they use. The list is remembered so later lookups don't need admin.
pub fn admin(action: AdminAction) -> Result<Scan, String> {
    let pre = match &action {
        AdminAction::Scan => String::new(),
        AdminAction::Create(drive) => {
            let d = drive.to_ascii_uppercase();
            if d.len() != 3 || !d.as_bytes()[0].is_ascii_alphabetic() || &d[1..] != ":\\" {
                return Err("Pick a drive like C:\\.".into());
            }
            format!("$r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{{Volume='{d}'; Context='ClientAccessible'}}; if ($r.ReturnValue -ne 0) {{ throw \"Windows couldn't make a restore point (code $($r.ReturnValue)). System protection may be off for {d}\" }}\n")
        }
        AdminAction::Delete(id) => {
            let ok = id.len() == 38 && id.starts_with('{') && id.ends_with('}') && id[1..37].chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            if !ok {
                return Err("That isn't a restore point id.".into());
            }
            format!("Get-CimInstance Win32_ShadowCopy | Where-Object {{ $_.ID -eq '{id}' }} | Remove-CimInstance\n")
        }
    };
    let tmp = std::env::temp_dir().join(format!("files-vss-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)));
    let (ps1, out) = (tmp.with_extension("ps1"), tmp.with_extension("json"));
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$out = '{out}'
try {{
{pre}$s = @(Get-CimInstance Win32_ShadowCopy | ForEach-Object {{ [pscustomobject]@{{ id = $_.ID; device = $_.DeviceObject; volume = $_.VolumeName; time = ([DateTimeOffset]$_.InstallDate).ToUnixTimeMilliseconds() }} }})
$st = @(Get-CimInstance Win32_ShadowStorage | ForEach-Object {{ [pscustomobject]@{{ volume = $_.Volume.DeviceID; used = [uint64]$_.UsedSpace; allocated = [uint64]$_.AllocatedSpace; max = [uint64]$_.MaxSpace }} }})
ConvertTo-Json -Depth 4 -InputObject @{{ ok = $true; shadows = $s; storage = $st }} | Set-Content -Encoding UTF8 -LiteralPath $out
}} catch {{
ConvertTo-Json -InputObject @{{ ok = $false; error = $_.Exception.Message }} | Set-Content -Encoding UTF8 -LiteralPath $out
}}
"#,
        out = out.display().to_string().replace('\'', "''"),
    );
    std::fs::write(&ps1, script).map_err(|e| e.to_string())?;
    let res = run_elevated("powershell.exe", &format!("-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\"", ps1.display()));
    let _ = std::fs::remove_file(&ps1);
    res?;
    let text = std::fs::read_to_string(&out).map_err(|_| "The admin step didn't finish.".to_string())?;
    let _ = std::fs::remove_file(&out);
    parse_scan(text.trim_start_matches('\u{feff}'))
}

fn parse_scan(text: &str) -> Result<Scan, String> {
    #[derive(Deserialize)]
    struct Raw {
        ok: bool,
        error: Option<String>,
        #[serde(default)]
        shadows: Vec<Shadow>,
        #[serde(default)]
        storage: Vec<Storage>,
    }
    let raw: Raw = serde_json::from_str(text).map_err(|e| format!("Couldn't read the restore point list: {e}"))?;
    if !raw.ok {
        return Err(raw.error.unwrap_or_else(|| "Windows refused.".into()));
    }
    let letters = volume_letters();
    let letter = |v: &str| letters.iter().find(|(g, _)| *g == v.to_lowercase()).map(|(_, l)| l.clone()).unwrap_or_default();
    let mut scan = Scan {
        shadows: raw.shadows.into_iter().map(|mut s| { s.drive = letter(&s.volume); s }).collect(),
        storage: raw.storage.into_iter().map(|mut s| { s.drive = letter(&s.volume); s }).collect(),
        scanned: std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0),
    };
    scan.shadows.sort_by_key(|s| std::cmp::Reverse(s.time));
    if let Some(p) = cache_path() {
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(p, serde_json::to_vec(&scan).unwrap());
    }
    Ok(scan)
}

#[cfg(windows)]
fn run_elevated(file: &str, args: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    let (verb, f, a) = (crate::wide("runas"), crate::wide(file), crate::wide(args));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = f.as_ptr();
    info.lpParameters = a.as_ptr();
    info.nShow = 0; // SW_HIDE
    if unsafe { ShellExecuteExW(&mut info) } == 0 || info.hProcess.is_null() {
        return Err("CANCELLED: Admin permission wasn't given.".into());
    }
    let mut code = 0u32;
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
    }
    Ok(())
}
#[cfg(not(windows))]
fn run_elevated(_: &str, _: &str) -> Result<(), String> {
    Err("Needs Windows.".into())
}

/* ---------- Listing versions ---------- */

/// Where a version of `rel` (relative to the share/drive root) lives in each snapshot.
fn snapshot_paths(path: &str) -> (String, Vec<(String, i64, String, String)>, bool, i64, String) {
    // (kind, [(id, time, path, source)], needs_admin, scanned)
    let norm = path.replace('/', "\\").trim_end_matches('\\').to_string();
    if let Some((live, snaps)) = test_roots() {
        if lower(&norm).starts_with(&lower(&live)) {
            let rel = norm[live.len()..].trim_start_matches('\\').to_string();
            let mut v = Vec::new();
            for e in std::fs::read_dir(&snaps).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(t) = gmt_time(&name) {
                    v.push((name.clone(), t, join(&join(&snaps, &name), &rel), "server".to_string()));
                }
            }
            return ("server".into(), v, false, 0, "Test snapshots (FILES_TEST_SNAPSHOTS).".into());
        }
    }
    let Some((root, rel)) = split_root(&norm) else { return ("none".into(), Vec::new(), false, 0, format!("{norm} isn't on a drive or share Files can ask for versions.")) };
    if is_remote(&root) {
        // Ask from the item's own folder first: the share root may not be readable (or may be a DFS link).
        let item = Path::new(&norm);
        let start = if item.is_dir() { item } else { item.parent().unwrap_or(item) };
        let mut dirs: Vec<String> = start.ancestors().map(|d| d.to_string_lossy().into_owned()).filter(|d| d.len() >= root.len() - 1).collect();
        if !dirs.iter().any(|d| d.eq_ignore_ascii_case(&root)) {
            dirs.push(root.clone());
        }
        let mut errors = Vec::new();
        let mut tokens = Vec::new();
        for dir in &dirs {
            match server_tokens(dir) {
                Ok(t) if !t.is_empty() => {
                    tokens = t;
                    break;
                }
                Ok(_) => errors.push(format!("{dir}: 0 snapshots")),
                Err(e) => errors.push(e),
            }
        }
        let note = if tokens.is_empty() {
            format!("{root} is a network drive. The file server listed no snapshots ({}).", errors.join("; "))
        } else {
            format!("{root} is a network drive. The file server lists {} snapshots.", tokens.len())
        };
        let v = tokens
            .into_iter()
            .filter_map(|t| gmt_time(&t).map(|time| (t.clone(), time, join(&format!("{root}{t}"), &rel), "server".to_string())))
            .collect();
        return ("server".into(), v, false, 0, note);
    }
    let scan = cached();
    let v = scan
        .shadows
        .iter()
        .filter(|s| s.drive.eq_ignore_ascii_case(&root))
        .map(|s| (s.id.clone(), s.time, join(&s.device, &rel), "local".to_string()))
        .collect();
    let note = if scan.scanned == 0 { format!("{root} is a drive on this PC. Its restore points haven't been looked up yet.") } else { format!("{root} is a drive on this PC. {} restore points on it.", scan.shadows.iter().filter(|s| s.drive.eq_ignore_ascii_case(&root)).count()) };
    ("local".into(), v, scan.scanned == 0, scan.scanned, note)
}

pub fn list(path: &str) -> Listing {
    let (kind, snaps, needs_admin, scanned, note) = snapshot_paths(path);
    let current = stat(Path::new(path));
    let mut versions: Vec<Version> = snaps
        .into_iter()
        .map(|(id, time, p, source)| {
            let st = stat(Path::new(&p));
            Version {
                id,
                time,
                exists: st.is_some(),
                dir: st.as_ref().is_some_and(|s| s.dir),
                size: st.as_ref().map(|s| s.size).unwrap_or(0),
                modified: st.as_ref().map(|s| s.modified).unwrap_or(0),
                path: p,
                changed: false,
                source,
            }
        })
        .collect();
    versions.sort_by_key(|v| std::cmp::Reverse(v.time));
    // A version counts when it differs from the next newer one (newest compared with the current item).
    let mut newer = current.as_ref().map(|c| (c.modified, c.size));
    for v in versions.iter_mut().filter(|v| v.exists) {
        let me = (v.modified, v.size);
        v.changed = v.dir || newer != Some(me);
        newer = Some(me);
    }
    Listing { kind, versions, needs_admin, scanned, current, note }
}

/// If `path` is inside a snapshot: the live path it shows and when the snapshot was taken.
#[derive(Serialize, Debug)]
pub struct Origin {
    pub original: String,
    pub time: i64,
}

pub fn origin(path: &str) -> Option<Origin> {
    let norm = path.replace('/', "\\");
    if let Some((live, snaps)) = test_roots() {
        if let Some(rest) = lower(&norm).starts_with(&lower(&snaps)).then(|| norm[snaps.len()..].trim_start_matches('\\').to_string()) {
            let (tok, rel) = rest.split_once('\\').unwrap_or((&rest, ""));
            if let Some(time) = gmt_time(tok) {
                return Some(Origin { original: join(&live, rel), time });
            }
        }
    }
    // H:\@GMT-…\rest or \\server\share\@GMT-…\rest
    let parts: Vec<&str> = norm.split('\\').collect();
    if let Some(i) = parts.iter().position(|p| gmt_time(p).is_some()) {
        let time = gmt_time(parts[i])?;
        let mut rest: Vec<&str> = parts.clone();
        rest.remove(i);
        let mut original = rest.join("\\");
        if original.len() == 2 && original.ends_with(':') {
            original.push('\\');
        }
        return Some(Origin { original, time });
    }
    let l = lower(&norm);
    cached().shadows.into_iter().find(|s| !s.drive.is_empty() && (l == lower(&s.device) || l.starts_with(&(lower(&s.device) + "\\")))).map(|s| {
        let rel = norm[s.device.len()..].trim_start_matches('\\');
        Origin { original: join(&s.drive, rel), time: s.time }
    })
}

/* ---------- Compare a folder with one of its versions ---------- */

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Diff {
    pub rel: String,
    /// "removed" (only in the version: deleted since), "added" (new since), "changed".
    pub state: String,
    pub dir: bool,
    pub size: u64,
    pub old_size: u64,
    pub modified: i64,
    pub old_modified: i64,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    pub diffs: Vec<Diff>,
    pub same: usize,
    pub truncated: bool,
}

const MAX_WALK: usize = 50_000;

fn walk(root: &Path) -> (std::collections::HashMap<String, Stat>, bool) {
    let mut out = std::collections::HashMap::new();
    let mut stack = vec![PathBuf::new()];
    let mut truncated = false;
    while let Some(rel) = stack.pop() {
        for e in std::fs::read_dir(root.join(&rel)).into_iter().flatten().flatten() {
            if out.len() >= MAX_WALK {
                truncated = true;
                break;
            }
            let r = rel.join(e.file_name());
            let Some(st) = stat(&e.path()) else { continue };
            if st.dir {
                stack.push(r.clone());
            }
            out.insert(r.to_string_lossy().into_owned(), st);
        }
    }
    (out, truncated)
}

pub fn compare(current: &str, version: &str) -> Comparison {
    let (now, t1) = walk(Path::new(current));
    let (old, t2) = walk(Path::new(version));
    let mut diffs = Vec::new();
    let mut same = 0;
    // Items inside a removed/added folder are reported as that folder only.
    let under = |set: &Vec<String>, r: &str| set.iter().any(|d| r.starts_with(&(d.clone() + "\\")));
    let mut gone_dirs = Vec::new();
    let mut new_dirs = Vec::new();
    let mut keys: Vec<&String> = old.keys().chain(now.keys().filter(|k| !old.contains_key(*k))).collect();
    keys.sort_by_key(|k| (k.matches('\\').count(), k.to_lowercase()));
    for k in keys {
        match (old.get(k), now.get(k)) {
            (Some(o), None) => {
                if under(&gone_dirs, k) {
                    continue;
                }
                if o.dir {
                    gone_dirs.push(k.clone());
                }
                diffs.push(Diff { rel: k.clone(), state: "removed".into(), dir: o.dir, size: 0, old_size: o.size, modified: 0, old_modified: o.modified });
            }
            (None, Some(n)) => {
                if under(&new_dirs, k) {
                    continue;
                }
                if n.dir {
                    new_dirs.push(k.clone());
                }
                diffs.push(Diff { rel: k.clone(), state: "added".into(), dir: n.dir, size: n.size, old_size: 0, modified: n.modified, old_modified: 0 });
            }
            (Some(o), Some(n)) => {
                if o.dir || n.dir || (o.size == n.size && o.modified == n.modified) {
                    same += 1;
                } else {
                    diffs.push(Diff { rel: k.clone(), state: "changed".into(), dir: false, size: n.size, old_size: o.size, modified: n.modified, old_modified: o.modified });
                }
            }
            (None, None) => {}
        }
    }
    Comparison { diffs, same, truncated: t1 || t2 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmt_tokens() {
        assert_eq!(gmt_time("@GMT-1970.01.01-00.00.00"), Some(0));
        assert_eq!(gmt_time("@GMT-2026.12.03-10.30.15"), Some(1_796_293_815_000));
        assert_eq!(gmt_time("@GMT-2026.13.03-10.30.15"), None);
        assert_eq!(gmt_time("Documents"), None);
    }

    #[test]
    fn roots_and_origin() {
        assert_eq!(split_root(r"H:\a\b\"), Some((r"H:\".into(), r"a\b".into())));
        assert_eq!(split_root(r"\\srv\share\x"), Some((r"\\srv\share\".into(), "x".into())));
        assert_eq!(split_root(r"\\srv\share"), Some((r"\\srv\share\".into(), "".into())));
        let o = origin(r"H:\@GMT-2026.12.03-10.30.15\Docs\a.txt").unwrap();
        assert_eq!((o.original.as_str(), o.time), (r"H:\Docs\a.txt", 1_796_293_815_000));
        assert_eq!(origin(r"H:\@GMT-2026.12.03-10.30.15").unwrap().original, r"H:\");
        assert_eq!(origin(r"\\srv\share\@GMT-2026.12.03-10.30.15\x").unwrap().original, r"\\srv\share\x");
        assert!(origin(r"C:\Users").is_none());
    }

    #[test]
    fn list_and_compare_with_test_snapshots() {
        let base = std::env::temp_dir().join(format!("files-versions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (live, snaps) = (base.join("live"), base.join("snaps"));
        let s1 = snaps.join("@GMT-2026.12.01-08.00.00");
        let s2 = snaps.join("@GMT-2026.12.02-08.00.00");
        for d in [&live, &s1, &s2] {
            std::fs::create_dir_all(d.join("sub")).unwrap();
        }
        std::fs::write(s1.join("a.txt"), "one").unwrap();
        std::fs::copy(s1.join("a.txt"), s2.join("a.txt")).unwrap(); // copy keeps the time: unchanged
        std::fs::write(live.join("a.txt"), "three!").unwrap();
        std::fs::write(s2.join("gone.txt"), "x").unwrap();
        std::fs::write(live.join("new.txt"), "x").unwrap();
        std::env::set_var("FILES_TEST_SNAPSHOTS", format!("{}|{}", live.display(), snaps.display()));
        let l = list(&live.join("a.txt").to_string_lossy());
        assert_eq!(l.kind, "server");
        assert_eq!(l.versions.len(), 2);
        assert!(l.versions[0].changed, "differs from current");
        assert!(!l.versions[1].changed, "same as the newer one");
        let o = origin(&s2.join("sub").to_string_lossy()).unwrap();
        assert_eq!(lower(&o.original), lower(&live.join("sub").to_string_lossy()));
        let c = compare(&live.to_string_lossy(), &s2.to_string_lossy());
        let st: Vec<(&str, &str)> = c.diffs.iter().map(|d| (d.rel.as_str(), d.state.as_str())).collect();
        assert!(st.contains(&("gone.txt", "removed")) && st.contains(&("new.txt", "added")) && st.contains(&("a.txt", "changed")), "{st:?}");
        std::env::remove_var("FILES_TEST_SNAPSHOTS");
        let _ = std::fs::remove_dir_all(&base);
    }
}
