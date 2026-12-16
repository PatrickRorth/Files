//! Tool: attributes and dates for many files. Reads read-only/hidden/system/archive and the created and
//! modified dates (plus a photo's "taken" date from its EXIF data), and sets them on files and folders.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub path: String,
    pub dir: bool,
    pub readonly: bool,
    pub hidden: bool,
    pub system: bool,
    pub archive: bool,
    /// Milliseconds since 1970.
    pub created: f64,
    pub modified: f64,
    /// When the photo was taken (EXIF DateTimeOriginal, local time read as local), if it has one.
    pub taken: Option<f64>,
    pub error: String,
}

/// What to set on one item; None leaves it as it is.
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Change {
    pub path: String,
    pub readonly: Option<bool>,
    pub hidden: Option<bool>,
    pub system: Option<bool>,
    pub archive: Option<bool>,
    pub created: Option<f64>,
    pub modified: Option<f64>,
}

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub path: String,
    pub reason: String,
}

const RO: u32 = 0x1;
const HID: u32 = 0x2;
const SYS: u32 = 0x4;
const ARC: u32 = 0x20;

fn ms(t: std::io::Result<SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

#[cfg(windows)]
fn attrs(md: &std::fs::Metadata) -> u32 {
    std::os::windows::fs::MetadataExt::file_attributes(md)
}
#[cfg(not(windows))]
fn attrs(md: &std::fs::Metadata) -> u32 {
    if md.permissions().readonly() { RO } else { 0 }
}

pub fn info(paths: &[String]) -> Vec<Info> {
    paths
        .iter()
        .map(|p| {
            let path = crate::forcedel::verbatim(Path::new(p));
            match std::fs::metadata(&path) {
                Ok(md) => {
                    let a = attrs(&md);
                    Info {
                        path: p.clone(),
                        dir: md.is_dir(),
                        readonly: a & RO != 0,
                        hidden: a & HID != 0,
                        system: a & SYS != 0,
                        archive: a & ARC != 0,
                        created: ms(md.created()),
                        modified: ms(md.modified()),
                        taken: if md.is_dir() || crate::cloud::only(&md) { None } else { taken(&path) },
                        error: String::new(),
                    }
                }
                Err(e) => Info { path: p.clone(), dir: false, readonly: false, hidden: false, system: false, archive: false, created: 0.0, modified: 0.0, taken: None, error: e.to_string() },
            }
        })
        .collect()
}

/// Sets the changes; returns what failed.
pub fn apply(changes: &[Change]) -> Vec<Failure> {
    let mut fails = Vec::new();
    for c in changes {
        if let Err(e) = apply_one(c) {
            fails.push(Failure { path: c.path.clone(), reason: e });
        }
    }
    fails
}

fn to_time(ms: f64) -> SystemTime {
    if ms >= 0.0 {
        UNIX_EPOCH + Duration::from_millis(ms as u64)
    } else {
        UNIX_EPOCH - Duration::from_millis((-ms) as u64)
    }
}

fn apply_one(c: &Change) -> Result<(), String> {
    let path = crate::forcedel::verbatim(Path::new(&c.path));
    let md = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    if c.created.is_some() || c.modified.is_some() {
        set_times(&path, c.created.map(to_time), c.modified.map(to_time)).map_err(|e| format!("Couldn't change the dates: {e}"))?;
    }
    let old = attrs(&md);
    let mut new = old;
    for (want, bit) in [(c.readonly, RO), (c.hidden, HID), (c.system, SYS), (c.archive, ARC)] {
        match want {
            Some(true) => new |= bit,
            Some(false) => new &= !bit,
            None => {}
        }
    }
    if new != old {
        set_attrs(&path, new, &md).map_err(|e| format!("Couldn't change the attributes: {e}"))?;
    }
    Ok(())
}

#[cfg(windows)]
fn set_times(p: &Path, created: Option<SystemTime>, modified: Option<SystemTime>) -> std::io::Result<()> {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    // Only "write attributes": works on read-only files and on folders.
    let f = std::fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(p)?;
    let mut t = std::fs::FileTimes::new();
    if let Some(m) = modified {
        t = t.set_modified(m);
    }
    if let Some(c) = created {
        t = t.set_created(c);
    }
    f.set_times(t)
}
#[cfg(not(windows))]
fn set_times(p: &Path, _: Option<SystemTime>, modified: Option<SystemTime>) -> std::io::Result<()> {
    let f = std::fs::File::options().write(true).open(p)?;
    if let Some(m) = modified {
        f.set_modified(m)?;
    }
    Ok(())
}

#[cfg(windows)]
fn set_attrs(p: &Path, a: u32, _: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
    let w: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    // FILE_ATTRIBUTE_NORMAL (0x80) is how Windows spells "none".
    let v = if a & !0x10 == 0 { 0x80 } else { a & !0x10 };
    if unsafe { SetFileAttributesW(w.as_ptr(), v) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(not(windows))]
fn set_attrs(p: &Path, a: u32, md: &std::fs::Metadata) -> std::io::Result<()> {
    let mut perm = md.permissions();
    perm.set_readonly(a & RO != 0);
    std::fs::set_permissions(p, perm)
}

/// A photo's taken date from JPEG or TIFF EXIF: DateTimeOriginal, else DateTime. Read as local time.
fn taken(p: &Path) -> Option<f64> {
    let e = p.extension()?.to_string_lossy().to_lowercase();
    if !["jpg", "jpeg", "jpe", "tif", "tiff", "dng", "nef", "cr2", "arw"].contains(&e.as_str()) {
        return None;
    }
    use std::io::Read;
    let mut buf = vec![0u8; 256 * 1024];
    let n = std::fs::File::open(p).ok()?.read(&mut buf).ok()?;
    buf.truncate(n);
    let tiff = if buf.starts_with(&[0xFF, 0xD8]) { jpeg_exif(&buf)? } else { &buf[..] };
    let s = exif_date(tiff)?;
    parse_exif_date(&s)
}

/// The TIFF block inside a JPEG's APP1 "Exif" segment.
fn jpeg_exif(b: &[u8]) -> Option<&[u8]> {
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let marker = b[i + 1];
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if marker == 0xE1 && b.get(i + 4..i + 10) == Some(b"Exif\0\0") {
            return b.get(i + 10..(i + 2 + len).min(b.len()));
        }
        if marker == 0xDA {
            return None; // image data starts; no EXIF before it
        }
        i += 2 + len;
    }
    None
}

fn exif_date(t: &[u8]) -> Option<String> {
    let le = match t.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |o: usize| t.get(o..o + 2).map(|s| if le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) });
    let u32_at = |o: usize| t.get(o..o + 4).map(|s| if le { u32::from_le_bytes([s[0], s[1], s[2], s[3]]) } else { u32::from_be_bytes([s[0], s[1], s[2], s[3]]) });
    // Finds `tag` in the IFD at `ifd`: (type, count, value offset field position).
    let find = |ifd: usize, tag: u16| -> Option<(u16, u32, usize)> {
        let n = u16_at(ifd)? as usize;
        (0..n.min(500)).find_map(|k| {
            let e = ifd + 2 + k * 12;
            (u16_at(e)? == tag).then(|| Some((u16_at(e + 2)?, u32_at(e + 4)?, e + 8))).flatten()
        })
    };
    let ascii = |(_, count, at): (u16, u32, usize)| -> Option<String> {
        let off = if count > 4 { u32_at(at)? as usize } else { at };
        let s = t.get(off..off + (count as usize).saturating_sub(1))?;
        Some(String::from_utf8_lossy(s).trim_matches(char::from(0)).trim().to_string())
    };
    let ifd0 = u32_at(4)? as usize;
    if let Some((_, _, at)) = find(ifd0, 0x8769) {
        let sub = u32_at(at)? as usize;
        if let Some(d) = find(sub, 0x9003).and_then(ascii) {
            return Some(d);
        }
    }
    find(ifd0, 0x0132).and_then(ascii)
}

/// "2024:06:01 14:30:05" (local time) → ms since 1970 (UTC), using this PC's time zone.
fn parse_exif_date(s: &str) -> Option<f64> {
    let n: Vec<i64> = s.split([':', ' ', '-', 'T']).filter(|x| !x.is_empty()).map(|x| x.parse().ok()).collect::<Option<Vec<_>>>()?;
    if n.len() < 6 || n[0] < 1900 || n[1] == 0 || n[2] == 0 {
        return None;
    }
    let local = days_from_civil(n[0], n[1], n[2]) * 86_400_000 + (n[3] * 3600 + n[4] * 60 + n[5]) * 1000;
    Some((local - local_offset_ms(local)) as f64)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// This PC's offset from UTC at about that (local) time, in ms; summer time included.
#[cfg(windows)]
fn local_offset_ms(local_ms: i64) -> i64 {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, TzSpecificLocalTimeToSystemTime};
    let ft = (local_ms + 11_644_473_600_000) * 10_000;
    let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut loc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe {
        if FileTimeToSystemTime(&f, &mut loc) == 0 || TzSpecificLocalTimeToSystemTime(std::ptr::null(), &loc, &mut utc) == 0 {
            return 0;
        }
    }
    let u = days_from_civil(utc.wYear as i64, utc.wMonth as i64, utc.wDay as i64) * 86_400_000 + (utc.wHour as i64 * 3600 + utc.wMinute as i64 * 60 + utc.wSecond as i64) * 1000;
    local_ms - (u + (local_ms % 1000))
}
#[cfg(not(windows))]
fn local_offset_ms(_: i64) -> i64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny JPEG with an EXIF block holding DateTimeOriginal.
    fn jpeg_with_date(date: &str) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(b"II*\0");
        t.extend_from_slice(&8u32.to_le_bytes());
        // IFD0: one entry, ExifIFD pointer → 26
        t.extend_from_slice(&1u16.to_le_bytes());
        t.extend_from_slice(&0x8769u16.to_le_bytes());
        t.extend_from_slice(&4u16.to_le_bytes());
        t.extend_from_slice(&1u32.to_le_bytes());
        t.extend_from_slice(&26u32.to_le_bytes());
        t.extend_from_slice(&0u32.to_le_bytes());
        // Exif IFD at 26: DateTimeOriginal, ASCII, 20 bytes at 44
        t.extend_from_slice(&1u16.to_le_bytes());
        t.extend_from_slice(&0x9003u16.to_le_bytes());
        t.extend_from_slice(&2u16.to_le_bytes());
        t.extend_from_slice(&20u32.to_le_bytes());
        t.extend_from_slice(&44u32.to_le_bytes());
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(date.as_bytes());
        t.push(0);
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE1];
        j.extend_from_slice(&((t.len() + 8) as u16).to_be_bytes());
        j.extend_from_slice(b"Exif\0\0");
        j.extend_from_slice(&t);
        j.extend_from_slice(&[0xFF, 0xD9]);
        j
    }

    #[test]
    fn reads_exif_and_sets_attributes_and_dates() {
        let d = std::env::temp_dir().join(format!("files-attrs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let photo = d.join("photo.jpg");
        std::fs::write(&photo, jpeg_with_date("2021:07:04 12:30:00")).unwrap();
        let txt = d.join("a.txt");
        std::fs::write(&txt, "x").unwrap();
        let ps = |p: &Path| p.to_string_lossy().into_owned();
        let i = info(&[ps(&photo), ps(&txt), ps(&d.join("sub"))]);
        let taken = i[0].taken.expect("taken date");
        // 2021-07-04 12:30 local is within a day of 10:30 UTC.
        assert!((taken - 1_625_394_600_000.0).abs() <= 14.0 * 3600.0 * 1000.0, "{taken}");
        assert!(i[1].taken.is_none() && i[2].dir);
        let when = 1_500_000_000_000.0;
        let fails = apply(&[
            Change { path: ps(&txt), readonly: Some(true), hidden: Some(true), modified: Some(when), created: Some(when - 86_400_000.0), ..Default::default() },
            Change { path: ps(&d.join("sub")), modified: Some(when), ..Default::default() },
            Change { path: ps(&photo), modified: Some(taken), ..Default::default() },
        ]);
        assert!(fails.is_empty(), "{fails:?}");
        let j = info(&[ps(&txt), ps(&d.join("sub")), ps(&photo)]);
        assert!(j[0].readonly && j[0].hidden);
        assert_eq!(j[0].modified, when);
        assert_eq!(j[0].created, when - 86_400_000.0);
        assert_eq!(j[1].modified, when);
        assert_eq!(j[2].modified, taken);
        // Dates change on a read-only file too, and attributes go back.
        assert!(apply(&[Change { path: ps(&txt), modified: Some(when + 1000.0), readonly: Some(false), hidden: Some(false), ..Default::default() }]).is_empty());
        let k = info(&[ps(&txt)]);
        assert!(!k[0].readonly && !k[0].hidden && k[0].modified == when + 1000.0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parses_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert!(parse_exif_date("0000:00:00 00:00:00").is_none());
    }
}
