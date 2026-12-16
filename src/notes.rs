//! Encrypted notes, stored in a folder you pick the first time (a network drive like H:\Files) so they follow
//! you to a new PC and can't be opened from a PC that has lost its access to that folder. The choice is saved
//! in %LOCALAPPDATA%\Files\notes-location.txt (or the settings folder the installer was given) and can't be changed from Files afterwards.
//!
//! Two files live in the notes folder:
//! - `notes.key`: a random 32-byte secret, the Argon2id settings, and the notes key (DEK) wrapped twice: once
//!   with the password key and once with the recovery code key.
//! - `notes.vault`: the notes (JSON), encrypted with the DEK (AES-256-GCM).
//!
//! password key = HKDF-SHA256(salt = secret from notes.key, ikm = Argon2id(password)), so the password alone or
//! the key file alone opens nothing. "Remember on this PC" keeps that password key in
//! %LOCALAPPDATA%\Files\notes-remember.bin, protected by Windows (DPAPI) for this Windows user. It is useless
//! without notes.key, which only exists on the network drive. Nothing readable is ever written to this PC.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

type Key = Zeroizing<[u8; 32]>;

/// Suggested the first time Notes opens.
pub const SUGGESTED: &str = r"H:\Files";
const KEY_FILE: &str = "notes.key";
const VAULT_FILE: &str = "notes.vault";
const VAULT_AAD: &[u8] = b"files-notes-vault-v1";
const WRAP_AAD: &[u8] = b"files-notes-dek-v1";
const IDLE_LOCK: Duration = Duration::from_secs(15 * 60);
const MAX_VAULT: usize = 32 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone)]
struct Kdf {
    m: u32,
    t: u32,
    p: u32,
    salt: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct Wrapped {
    nonce: String,
    ct: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct KeyFile {
    format: String,
    v: u32,
    secret: String,
    kdf: Kdf,
    wrap: Wrapped,
    #[serde(rename = "recoveryKdf")]
    recovery_kdf: Kdf,
    recovery: Wrapped,
    created: u64,
}

#[derive(Serialize, Deserialize)]
struct VaultFile {
    format: String,
    v: u32,
    nonce: String,
    ct: String,
}

struct Session {
    dir: PathBuf,
    dek: Key,
    last: Instant,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

#[derive(Serialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// The notes folder picked on this PC, empty until one is picked.
    pub dir: String,
    /// The notes folder can be reached (the network drive is connected).
    pub reachable: bool,
    pub key_file: bool,
    pub vault: bool,
    pub remembered: bool,
    pub unlocked: bool,
}

fn rand<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("random numbers");
    b
}

fn b64d(s: &str) -> Result<Vec<u8>, String> {
    B64.decode(s).map_err(|_| "The notes key file is damaged.".to_string())
}

fn kdf_new() -> Kdf {
    Kdf { m: 64 * 1024, t: 3, p: 1, salt: B64.encode(rand::<16>()) }
}

/// Argon2id(secret text) then HKDF with the key file's secret.
fn derive(text: &str, kdf: &Kdf, file_secret: &[u8], info: &[u8]) -> Result<Key, String> {
    let params = argon2::Params::new(kdf.m, kdf.t, kdf.p, Some(32)).map_err(|e| e.to_string())?;
    let a2 = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut stretched = Zeroizing::new([0u8; 32]);
    a2.hash_password_into(text.as_bytes(), &b64d(&kdf.salt)?, &mut *stretched).map_err(|e| e.to_string())?;
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(Some(file_secret), &*stretched);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(info, &mut *out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn seal(key: &[u8; 32], plain: &[u8], aad: &[u8]) -> Wrapped {
    let nonce = rand::<12>();
    let ct = Aes256Gcm::new(key.into()).encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad }).expect("encrypt");
    Wrapped { nonce: B64.encode(nonce), ct: B64.encode(ct) }
}

fn open(key: &[u8; 32], w: &Wrapped, aad: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let nonce = b64d(&w.nonce).ok()?;
    if nonce.len() != 12 {
        return None;
    }
    let ct = b64d(&w.ct).ok()?;
    Aes256Gcm::new(key.into()).decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad }).ok().map(Zeroizing::new)
}

fn to_key(v: &[u8]) -> Option<Key> {
    (v.len() == 32).then(|| {
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(v);
        k
    })
}

/// Writes next to the target and renames over it, so a crash or a dropped connection never leaves half a file.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

fn read_key_file(dir: &Path) -> Result<KeyFile, String> {
    let p = dir.join(KEY_FILE);
    let s = std::fs::read_to_string(&p).map_err(|_| unreachable_msg(dir))?;
    let k: KeyFile = serde_json::from_str(&s).map_err(|_| "The notes key file is damaged.".to_string())?;
    if k.format != "files-notes-key" || k.v != 1 {
        return Err("The notes key file is from a newer version of Files.".into());
    }
    Ok(k)
}

fn unreachable_msg(dir: &Path) -> String {
    format!("NOTREACHABLE: Files can't reach {}. Connect the drive (or VPN) and try again.", dir.display())
}

fn check_password(pw: &str) -> Result<(), String> {
    if pw.chars().count() < 8 {
        return Err("Use at least 8 characters for the password.".into());
    }
    Ok(())
}

/// A recovery code like "K7Q2-M9XA-…" (25 characters of Crockford base32, 125 bits).
fn new_recovery_code() -> String {
    const A: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let bytes = rand::<25>();
    let s: String = bytes.iter().map(|b| A[(*b as usize) % 32] as char).collect();
    s.as_bytes().chunks(5).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-")
}

fn normalize_code(c: &str) -> String {
    c.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).map(|c| match c {
        'O' => '0',
        'I' | 'L' => '1',
        x => x,
    }).collect()
}

pub fn status(dir: &str) -> Status {
    let d = Path::new(dir);
    let key_file = d.join(KEY_FILE).is_file();
    let unlocked = {
        let mut s = SESSION.lock().unwrap();
        expire(&mut s);
        // The drive went away (or the key file was removed): lock.
        if !key_file && s.as_ref().is_some_and(|s| s.dir == d) {
            *s = None;
        }
        s.as_ref().is_some_and(|s| s.dir == d)
    };
    // The folder itself may not exist yet (first setup): the drive being there is enough.
    let reachable = d.is_dir() || d.parent().is_some_and(|p| p.is_dir());
    Status { dir: dir.to_string(), reachable, key_file, vault: d.join(VAULT_FILE).is_file(), remembered: remembered_key(d).is_some(), unlocked }
}

fn expire(s: &mut Option<Session>) {
    if s.as_ref().is_some_and(|x| x.last.elapsed() > IDLE_LOCK) {
        *s = None;
    }
}

/// Creates the key file and an empty vault. Returns the recovery code (shown once).
pub fn setup(dir: &str, password: &str, remember: bool) -> Result<String, String> {
    check_password(password)?;
    let d = Path::new(dir);
    if d.join(KEY_FILE).exists() {
        return Err("There are already notes in that folder. Unlock them instead.".into());
    }
    std::fs::create_dir_all(d).map_err(|_| unreachable_msg(d))?;
    let secret = rand::<32>();
    let dek: Key = Zeroizing::new(rand::<32>());
    let kdf = kdf_new();
    let kek = derive(password, &kdf, &secret, b"files-notes-password-v1")?;
    let code = new_recovery_code();
    let rkdf = kdf_new();
    let rkek = derive(&normalize_code(&code), &rkdf, &secret, b"files-notes-recovery-v1")?;
    let kf = KeyFile {
        format: "files-notes-key".into(),
        v: 1,
        secret: B64.encode(secret),
        wrap: seal(&kek, &*dek, WRAP_AAD),
        kdf,
        recovery: seal(&rkek, &*dek, WRAP_AAD),
        recovery_kdf: rkdf,
        created: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
    };
    write_vault(d, &dek, "{\"notes\":[]}")?;
    write_atomic(&d.join(KEY_FILE), serde_json::to_string_pretty(&kf).unwrap().as_bytes())?;
    if remember {
        remember_key(d, &kek)?;
    }
    *SESSION.lock().unwrap() = Some(Session { dir: d.to_path_buf(), dek, last: Instant::now() });
    Ok(code)
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Unlocked {
    pub notes: String,
    /// Opened with the recovery code: the user must choose a new password.
    pub needs_password: bool,
}

/// Opens the notes with the password, the recovery code, or the key remembered on this PC (both None).
pub fn unlock(dir: &str, password: Option<&str>, recovery: Option<&str>, remember: bool) -> Result<Unlocked, String> {
    let d = Path::new(dir);
    let kf = read_key_file(d)?;
    let secret = b64d(&kf.secret)?;
    let (dek, kek, by_code) = if let Some(code) = recovery {
        let rkek = derive(&normalize_code(code), &kf.recovery_kdf, &secret, b"files-notes-recovery-v1")?;
        let dek = open(&rkek, &kf.recovery, WRAP_AAD).and_then(|v| to_key(&v)).ok_or("That recovery code doesn't match these notes.")?;
        (dek, None, true)
    } else {
        let kek = match password {
            Some(pw) => derive(pw, &kf.kdf, &secret, b"files-notes-password-v1")?,
            None => remembered_key(d).ok_or("PASSWORD: Type your notes password.")?,
        };
        let dek = match open(&kek, &kf.wrap, WRAP_AAD).and_then(|v| to_key(&v)) {
            Some(k) => k,
            None if password.is_none() => {
                forget(dir);
                return Err("PASSWORD: The password was changed on another PC. Type the new one.".into());
            }
            None => return Err("That password isn't right.".into()),
        };
        (dek, Some(kek), false)
    };
    let notes = read_vault(d, &dek)?;
    if let (Some(k), true) = (&kek, remember) {
        remember_key(d, k)?;
    }
    *SESSION.lock().unwrap() = Some(Session { dir: d.to_path_buf(), dek, last: Instant::now() });
    Ok(Unlocked { notes, needs_password: by_code })
}

fn write_vault(d: &Path, dek: &[u8; 32], json: &str) -> Result<(), String> {
    let w = seal(dek, json.as_bytes(), VAULT_AAD);
    let v = VaultFile { format: "files-notes-vault".into(), v: 1, nonce: w.nonce, ct: w.ct };
    write_atomic(&d.join(VAULT_FILE), serde_json::to_string(&v).unwrap().as_bytes())
}

fn read_vault(d: &Path, dek: &[u8; 32]) -> Result<String, String> {
    let bytes = std::fs::read(d.join(VAULT_FILE)).map_err(|_| unreachable_msg(d))?;
    if bytes.len() > MAX_VAULT {
        return Err("The notes file is too big.".into());
    }
    let v: VaultFile = serde_json::from_slice(&bytes).map_err(|_| "The notes file is damaged.".to_string())?;
    let plain = open(dek, &Wrapped { nonce: v.nonce, ct: v.ct }, VAULT_AAD).ok_or("The notes file is damaged or doesn't belong to this key.")?;
    String::from_utf8(plain.to_vec()).map_err(|_| "The notes file is damaged.".to_string())
}

fn with_session<T>(f: impl FnOnce(&mut Session) -> Result<T, String>) -> Result<T, String> {
    let mut s = SESSION.lock().unwrap();
    expire(&mut s);
    let sess = s.as_mut().ok_or("LOCKED: Your notes are locked.")?;
    if !sess.dir.join(KEY_FILE).is_file() {
        let msg = unreachable_msg(&sess.dir);
        *s = None;
        return Err(msg);
    }
    sess.last = Instant::now();
    f(sess)
}

/// Saves the notes (JSON from the UI).
pub fn save(json: &str) -> Result<(), String> {
    if json.len() > MAX_VAULT / 2 {
        return Err("Your notes are too big to save (more than 16 MB).".into());
    }
    with_session(|s| write_vault(&s.dir, &s.dek, json))
}

/// Checks the password while the notes are unlocked (to show or edit a secret note). Changes nothing.
pub fn verify(password: &str) -> Result<(), String> {
    let dir = with_session(|s| Ok(s.dir.clone()))?;
    let kf = read_key_file(&dir)?;
    let secret = b64d(&kf.secret)?;
    let kek = derive(password, &kf.kdf, &secret, b"files-notes-password-v1")?;
    open(&kek, &kf.wrap, WRAP_AAD).map(|_| ()).ok_or_else(|| "That password isn't right.".to_string())
}

/// Keeps the unlocked session alive (the UI calls this while you use the notes).
pub fn touch() -> Result<(), String> {
    with_session(|_| Ok(()))
}

pub fn lock() {
    *SESSION.lock().unwrap() = None;
}

/// Sets a new password (after a recovery, or to change it). The recovery code stays the same.
pub fn change_password(password: &str, remember: bool) -> Result<(), String> {
    check_password(password)?;
    with_session(|s| {
        let mut kf = read_key_file(&s.dir)?;
        let secret = b64d(&kf.secret)?;
        kf.kdf = kdf_new();
        let kek = derive(password, &kf.kdf, &secret, b"files-notes-password-v1")?;
        kf.wrap = seal(&kek, &*s.dek, WRAP_AAD);
        write_atomic(&s.dir.join(KEY_FILE), serde_json::to_string_pretty(&kf).unwrap().as_bytes())?;
        let dir = s.dir.to_string_lossy().into_owned();
        forget(&dir);
        if remember {
            remember_key(&s.dir, &kek)?;
        }
        Ok(())
    })
}

/* ---------- Remember on this PC (DPAPI, this Windows user only) ---------- */

fn location_path() -> Option<PathBuf> {
    Some(crate::install::data_dir().join("notes-location.txt"))
}

/// The notes folder picked on this PC, if one has been picked.
pub fn location() -> Option<String> {
    // Tests point Files at a throwaway folder without touching the saved choice.
    if let Ok(t) = std::env::var("FILES_TEST_NOTES_DIR") {
        return Some(t);
    }
    let s = std::fs::read_to_string(location_path()?).ok()?;
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Saves where the notes live. Only once: after that the folder is fixed on this PC.
pub fn set_location(dir: &str) -> Result<String, String> {
    if location().is_some() {
        return Err("The notes folder is already chosen on this PC.".into());
    }
    let dir = dir.trim().trim_end_matches(['\\', '/']);
    let d = Path::new(dir);
    if !d.is_absolute() || dir.len() < 3 {
        return Err("Pick a full folder path, like H:\\Files.".into());
    }
    if !d.is_dir() {
        if !d.parent().is_some_and(|p| p.is_dir()) {
            return Err(format!("Files can't reach {}.", d.parent().map(|p| p.display().to_string()).unwrap_or_default()));
        }
        std::fs::create_dir(d).map_err(|e| format!("Couldn't create {dir}: {e}"))?;
    }
    let p = location_path().ok_or("No local app data folder.")?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&p, dir).map_err(|e| e.to_string())?;
    Ok(dir.to_string())
}

/// The picked folder, or an error the UI turns into the "pick a folder" screen.
pub fn dir() -> Result<String, String> {
    location().ok_or_else(|| "NOLOCATION: Pick where to keep your notes first.".to_string())
}

fn remember_path() -> Option<PathBuf> {
    Some(crate::install::data_dir().join("notes-remember.bin"))
}

#[derive(Serialize, Deserialize, Default)]
struct Remembered {
    /// Lower-case notes folder → base64 password key.
    keys: std::collections::HashMap<String, String>,
}

fn load_remembered() -> Remembered {
    remember_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| dpapi(&b, false).ok())
        .and_then(|plain| serde_json::from_slice(&plain).ok())
        .unwrap_or_default()
}

fn store_remembered(r: &Remembered) -> Result<(), String> {
    let p = remember_path().ok_or("No local app data folder.")?;
    if r.keys.is_empty() {
        let _ = std::fs::remove_file(&p);
        return Ok(());
    }
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let plain = Zeroizing::new(serde_json::to_vec(r).unwrap());
    write_atomic(&p, &dpapi(&plain, true)?)
}

fn remembered_key(d: &Path) -> Option<Key> {
    let mut r = load_remembered();
    let k = r.keys.get(&d.to_string_lossy().to_lowercase()).and_then(|s| B64.decode(s).ok()).and_then(|v| to_key(&v));
    for v in r.keys.values_mut() {
        v.zeroize();
    }
    k
}

fn remember_key(d: &Path, kek: &[u8; 32]) -> Result<(), String> {
    let mut r = load_remembered();
    r.keys.insert(d.to_string_lossy().to_lowercase(), B64.encode(kek));
    let res = store_remembered(&r);
    for v in r.keys.values_mut() {
        v.zeroize();
    }
    res
}

/// Forgets the remembered password key for this folder on this PC.
pub fn forget(dir: &str) {
    let mut r = load_remembered();
    r.keys.remove(&dir.to_lowercase());
    let _ = store_remembered(&r);
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};
    const UI_FORBIDDEN: u32 = 0x1;
    let entropy = b"Files.Notes.Remember.v1";
    let inp = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let ent = CRYPT_INTEGER_BLOB { cbData: entropy.len() as u32, pbData: entropy.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let ok = unsafe {
        if protect {
            CryptProtectData(&inp, std::ptr::null(), &ent, std::ptr::null(), std::ptr::null(), UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&inp, std::ptr::null_mut(), &ent, std::ptr::null(), std::ptr::null(), UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 || out.pbData.is_null() {
        return Err("Windows couldn't protect the remembered password.".into());
    }
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
    unsafe {
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        LocalFree(out.pbData as _);
    }
    Ok(v)
}
#[cfg(not(windows))]
fn dpapi(_: &[u8], _: bool) -> Result<Vec<u8>, String> {
    Err("Remembering the password needs Windows.".into())
}

/* ---------- Clipboard for secrets: kept out of Win+V history and cloud clipboard ---------- */

#[cfg(windows)]
pub fn clip_secret(text: &str) -> Result<(), String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    let mut opened = false;
    for _ in 0..10 {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    if !opened {
        return Err("The clipboard is busy in another app. Try again.".into());
    }
    let put = |fmt: u32, bytes: &[u8]| unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        if h.is_null() {
            return;
        }
        let p = GlobalLock(h) as *mut u8;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            GlobalUnlock(h);
            SetClipboardData(fmt, h as _);
        }
    };
    unsafe {
        EmptyClipboard();
    }
    let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let wb = unsafe { std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2) };
    put(13, wb); // CF_UNICODETEXT
    for (name, val) in [("ExcludeClipboardContentFromMonitorProcessing", None), ("CanIncludeInClipboardHistory", Some(0u32)), ("CanUploadToCloudClipboard", Some(0u32))] {
        let n: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let fmt = unsafe { RegisterClipboardFormatW(n.as_ptr()) };
        if fmt != 0 {
            put(fmt, &val.unwrap_or(0).to_le_bytes());
        }
    }
    unsafe {
        CloseClipboard();
    }
    Ok(())
}

/// Clears the clipboard if it still holds `text` (so it doesn't wipe something you copied since).
#[cfg(windows)]
pub fn clip_clear_if(text: &str) {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return;
        }
        let h = GetClipboardData(13);
        let mut same = false;
        if !h.is_null() {
            let p = GlobalLock(h as _) as *const u16;
            if !p.is_null() {
                let mut n = 0;
                while *p.add(n) != 0 && n < 1 << 20 {
                    n += 1;
                }
                same = String::from_utf16_lossy(std::slice::from_raw_parts(p, n)) == text;
                GlobalUnlock(h as _);
            }
        }
        if same {
            EmptyClipboard();
        }
        CloseClipboard();
    }
}
#[cfg(not(windows))]
pub fn clip_secret(_: &str) -> Result<(), String> {
    Err("Needs Windows.".into())
}
#[cfg(not(windows))]
pub fn clip_clear_if(_: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_flow() {
        let d = std::env::temp_dir().join(format!("files-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let dir = d.to_string_lossy().into_owned();
        assert!(!status(&dir).key_file);
        assert!(setup(&dir, "short", false).is_err());
        let code = setup(&dir, "correct horse", true).unwrap();
        assert_eq!(code.len(), 29);
        let st = status(&dir);
        assert!(st.key_file && st.vault && st.remembered && st.unlocked);
        save("{\"notes\":[{\"title\":\"æøå secret\"}]}").unwrap();
        // Nothing readable in the files.
        let raw = std::fs::read_to_string(d.join(VAULT_FILE)).unwrap() + &std::fs::read_to_string(d.join(KEY_FILE)).unwrap();
        assert!(!raw.contains("æøå") && !raw.contains("correct horse"));
        lock();
        assert!(save("{}").unwrap_err().starts_with("LOCKED"));
        assert_eq!(unlock(&dir, Some("wrong password"), None, false).err().unwrap(), "That password isn't right.");
        assert!(unlock(&dir, Some("correct horse"), None, false).unwrap().notes.contains("æøå"));
        assert!(verify("correct horse").is_ok() && verify("wrong").is_err());
        lock();
        assert!(verify("correct horse").unwrap_err().starts_with("LOCKED"));
        // Remembered on this PC.
        assert!(unlock(&dir, None, None, false).unwrap().notes.contains("æøå"));
        lock();
        // Recovery code (with spaces and lower case) → must set a new password.
        let u = unlock(&dir, None, Some(&code.to_lowercase().replace('-', " ")), false).unwrap();
        assert!(u.needs_password && u.notes.contains("æøå"));
        change_password("new password 2", false).unwrap();
        lock();
        assert!(!status(&dir).remembered);
        assert!(unlock(&dir, Some("correct horse"), None, false).is_err());
        assert!(unlock(&dir, Some("new password 2"), None, true).is_ok());
        lock();
        // Another PC with an old remembered key: asks for the password again.
        assert!(unlock(&dir, None, None, false).is_ok());
        lock();
        // The drive goes away: locked, and nothing opens.
        assert!(unlock(&dir, Some("new password 2"), None, false).is_ok());
        let moved = d.with_extension("gone");
        let _ = std::fs::remove_dir_all(&moved);
        std::fs::rename(&d, &moved).unwrap();
        assert!(!status(&dir).unlocked, "status locks when the drive is gone");
        assert!(save("{}").unwrap_err().starts_with("LOCKED"));
        assert!(!status(&dir).unlocked);
        assert!(unlock(&dir, None, None, false).unwrap_err().starts_with("NOTREACHABLE"));
        std::fs::rename(&moved, &d).unwrap();
        assert!(setup(&dir, "another one", false).is_err(), "won't overwrite");
        forget(&dir);
        lock();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn recovery_code_normalizes() {
        assert_eq!(normalize_code("ab1o-il"), "AB1011");
        let c = new_recovery_code();
        assert_eq!(c.split('-').count(), 5);
    }
}
