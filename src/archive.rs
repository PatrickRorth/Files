//! ZIP files as folders: paths like `C:\x\photos.zip\2024\a.jpg` are listed, read and extracted straight from the
//! ZIP. Other archive types (7z, rar, tar…) are only extracted, with 7-Zip if it is installed or Windows' tar.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

pub type Zip = zip::ZipArchive<BufReader<File>>;

/// One entry inside a ZIP. `name` is the full path inside it, with `/` and no trailing slash.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified: f64,
    pub index: Option<usize>,
}

pub fn is_zip(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// Archive types Files can extract (ZIP itself, the rest through 7-Zip or tar).
pub fn is_archive(p: &Path) -> bool {
    let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    [".zip", ".7z", ".rar", ".tar", ".gz", ".tgz", ".bz2", ".tbz2", ".xz", ".txz", ".cab", ".iso", ".zst"].iter().any(|x| n.ends_with(x))
}

/// For a path inside a ZIP (or the ZIP file itself): the ZIP file and the path inside it (`a/b`, or "" for the top).
/// Real folders and files win: this only applies when the path isn't an ordinary folder.
pub fn split(p: &str) -> Option<(PathBuf, String)> {
    let path = Path::new(p);
    if let Ok(m) = std::fs::metadata(path) {
        return (m.is_file() && is_zip(path)).then(|| (path.to_path_buf(), String::new()));
    }
    let mut inner: Vec<String> = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        inner.push(cur.file_name()?.to_string_lossy().into_owned());
        if let Ok(m) = std::fs::metadata(parent) {
            if m.is_file() && is_zip(parent) {
                inner.reverse();
                return Some((parent.to_path_buf(), inner.join("/")));
            }
            return None;
        }
        cur = parent;
    }
    None
}

pub fn open(zip: &Path) -> Result<Zip, String> {
    let f = File::open(zip).map_err(|e| format!("Couldn't open {}: {e}", zip.display()))?;
    zip::ZipArchive::new(BufReader::new(f)).map_err(|e| format!("{} isn't a ZIP file Files can read ({e}).", zip.display()))
}

/// ZIP names are UTF-8 when the ZIP says so; older Windows ZIPs use the console code page (CP850 in Denmark).
pub fn decode_name(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
        unsafe {
            let n = MultiByteToWideChar(CP_OEMCP, 0, raw.as_ptr(), raw.len() as i32, std::ptr::null_mut(), 0);
            if n > 0 {
                let mut w = vec![0u16; n as usize];
                MultiByteToWideChar(CP_OEMCP, 0, raw.as_ptr(), raw.len() as i32, w.as_mut_ptr(), n);
                return String::from_utf16_lossy(&w);
            }
        }
    }
    String::from_utf8_lossy(raw).into_owned()
}

/// A ZIP name made safe: `/` separators, no leading slash, and never `..` (so nothing lands outside the target).
pub fn clean(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split(['/', '\\']).filter(|s| !s.is_empty() && *s != ".").collect();
    if parts.is_empty() || parts.iter().any(|s| *s == ".." || s.contains(':')) {
        return None;
    }
    Some(parts.join("/"))
}

/// Every entry, with the folders that only exist as part of a path added.
pub fn items(z: &mut Zip) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for i in 0..z.len() {
        let Ok(f) = z.by_index_raw(i) else { continue };
        let Some(name) = clean(&decode_name(f.name_raw())) else { continue };
        let dir = f.is_dir();
        let modified = f.last_modified().map(zip_time_ms).unwrap_or(0.0);
        let size = f.size();
        drop(f);
        // Parent folders that have no entry of their own.
        let mut acc = String::new();
        let comps: Vec<&str> = name.split('/').collect();
        for c in &comps[..comps.len() - 1] {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(c);
            if seen.insert(acc.to_lowercase()) {
                out.push(Item { name: acc.clone(), dir: true, size: 0, modified, index: None });
            }
        }
        if seen.insert(name.to_lowercase()) {
            out.push(Item { name, dir, size: if dir { 0 } else { size }, modified, index: Some(i) });
        } else if let Some(it) = out.iter_mut().find(|it| it.name.eq_ignore_ascii_case(&name)) {
            // A folder entry that came after its files: keep its date.
            it.index = Some(i);
            it.modified = modified;
        }
    }
    out
}

/// What is directly inside `inner` ("" = the top of the ZIP).
pub fn list(zip: &Path, inner: &str) -> Result<Vec<Item>, String> {
    let mut z = open(zip)?;
    let all = items(&mut z);
    if !inner.is_empty() && !all.iter().any(|it| it.dir && it.name.eq_ignore_ascii_case(inner)) {
        return Err(format!("“{inner}” isn't in {}.", zip.display()));
    }
    let prefix = if inner.is_empty() { String::new() } else { format!("{}/", inner.to_lowercase()) };
    Ok(all
        .into_iter()
        .filter(|it| {
            let l = it.name.to_lowercase();
            l.starts_with(&prefix) && !l[prefix.len()..].is_empty() && !l[prefix.len()..].contains('/')
        })
        .collect())
}

pub fn stat(zip: &Path, inner: &str) -> Option<Item> {
    let mut z = open(zip).ok()?;
    items(&mut z).into_iter().find(|it| it.name.eq_ignore_ascii_case(inner))
}

/// The first `max` bytes of a file inside a ZIP.
pub fn read_head(zip: &Path, inner: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut z = open(zip)?;
    let it = items(&mut z).into_iter().find(|it| !it.dir && it.name.eq_ignore_ascii_case(inner)).ok_or("That file isn't in the ZIP.")?;
    let f = z.by_index(it.index.ok_or("That file isn't in the ZIP.")?).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

/// Extracts one file to a temporary folder (for opening and previewing it) and returns where it went.
pub fn to_temp(zip: &Path, inner: &str) -> Result<PathBuf, String> {
    let mut z = open(zip)?;
    let it = items(&mut z).into_iter().find(|it| !it.dir && it.name.eq_ignore_ascii_case(inner)).ok_or("That file isn't in the ZIP.")?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&(zip.to_string_lossy().to_lowercase(), it.name.to_lowercase(), it.size, it.modified as u64), &mut h);
    let dir = std::env::temp_dir().join("Files-zip").join(format!("{:016x}", std::hash::Hasher::finish(&h)));
    let out = dir.join(it.name.rsplit('/').next().unwrap_or("file"));
    if out.metadata().is_ok_and(|m| m.len() == it.size) {
        return Ok(out);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut f = z.by_index(it.index.ok_or("That file isn't in the ZIP.")?).map_err(|e| e.to_string())?;
    let mut w = File::create(&out).map_err(|e| e.to_string())?;
    std::io::copy(&mut f, &mut w).map_err(|e| format!("Couldn't extract it: {e}"))?;
    Ok(out)
}

/// 7-Zip's command-line program, if 7-Zip is installed.
pub fn seven_zip() -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .map(|p| PathBuf::from(p).join("7-Zip").join("7z.exe"))
        .collect();
    if let Some(path) = std::env::var_os("PATH") {
        c.extend(std::env::split_paths(&path).map(|p| p.join("7z.exe")));
    }
    c.into_iter().find(|p| p.is_file())
}

/// Windows stores ZIP times as local wall-clock time; this turns one into Unix milliseconds.
fn zip_time_ms(t: zip::DateTime) -> f64 {
    let days = days_from_civil(t.year() as i64, t.month() as i64, t.day() as i64);
    let local = (days * 86400 + t.hour() as i64 * 3600 + t.minute() as i64 * 60 + t.second() as i64) as f64 * 1000.0;
    local - local_offset_ms(local)
}

/// A file's modified time as a ZIP time (local wall-clock time).
pub fn to_zip_time(t: std::time::SystemTime) -> zip::DateTime {
    let ms = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0);
    let local = ((ms + local_offset_ms(ms)) / 1000.0) as i64;
    let (days, secs) = (local.div_euclid(86400), local.rem_euclid(86400));
    let (y, m, d) = civil_from_days(days);
    zip::DateTime::from_date_and_time(y.clamp(1980, 2107) as u16, m as u8, d as u8, (secs / 3600) as u8, (secs % 3600 / 60) as u8, (secs % 60) as u8)
        .unwrap_or_default()
}

/// How far local time is ahead of UTC around this moment (Unix ms), in ms.
fn local_offset_ms(ms: f64) -> f64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
        let ticks = ((ms + 11_644_473_600_000.0) * 10_000.0) as u64;
        let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let mut local = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } != 0 {
            let l = ((local.dwHighDateTime as u64) << 32) | local.dwLowDateTime as u64;
            return (l as f64 - ticks as f64) / 10_000.0;
        }
    }
    let _ = ms;
    0.0
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip_and_names_are_safe() {
        for days in [0, 3653, 19000, 20425] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(clean("/a//b\\c.txt").as_deref(), Some("a/b/c.txt"));
        assert_eq!(clean("../evil"), None);
        assert_eq!(clean("C:/evil"), None);
        assert_eq!(decode_name("æøå.txt".as_bytes()), "æøå.txt");
    }
}
