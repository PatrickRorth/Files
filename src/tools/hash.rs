//! Tool 1: hash check. File hashes (MD5, SHA-1, SHA-256, SHA-512) and Authenticode signature info.

use super::jobs::{cancelled, Reporter};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::sync::atomic::AtomicBool;

#[cfg(test)]
const ALGOS: [&str; 4] = ["sha256", "sha1", "md5", "sha512"];

enum Hasher {
    Md5(md5::Md5),
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
    Sha512(sha2::Sha512),
}

impl Hasher {
    fn new(algo: &str) -> Option<Hasher> {
        Some(match algo {
            "md5" => Hasher::Md5(md5::Md5::new()),
            "sha1" => Hasher::Sha1(sha1::Sha1::new()),
            "sha256" => Hasher::Sha256(sha2::Sha256::new()),
            "sha512" => Hasher::Sha512(sha2::Sha512::new()),
            _ => return None,
        })
    }
    fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Md5(h) => h.update(data),
            Hasher::Sha1(h) => h.update(data),
            Hasher::Sha256(h) => h.update(data),
            Hasher::Sha512(h) => h.update(data),
        }
    }
    fn hex(self) -> String {
        let bytes: Vec<u8> = match self {
            Hasher::Md5(h) => h.finalize().to_vec(),
            Hasher::Sha1(h) => h.finalize().to_vec(),
            Hasher::Sha256(h) => h.finalize().to_vec(),
            Hasher::Sha512(h) => h.finalize().to_vec(),
        };
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Hashes `path` with every algorithm in `algos` in one pass over the file.
pub fn hash_file(path: &str, algos: &[String], cancel: &AtomicBool, rep: &mut Reporter) -> Result<BTreeMap<String, String>, String> {
    let mut hashers: Vec<(String, Hasher)> = algos
        .iter()
        .filter_map(|a| Hasher::new(&a.to_lowercase()).map(|h| (a.to_lowercase(), h)))
        .collect();
    if hashers.is_empty() {
        return Err("Pick at least one hash type.".into());
    }
    let mut f = File::open(path).map_err(|e| crate::friendly(e))?;
    let total = f.metadata().map(|m| m.len()).unwrap_or(0);
    if f.metadata().map(|m| m.is_dir()).unwrap_or(false) {
        return Err("Pick a file, not a folder.".into());
    }
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        if cancelled(cancel) {
            return Err("Cancelled.".into());
        }
        let n = f.read(&mut buf).map_err(|e| crate::friendly(e))?;
        if n == 0 {
            break;
        }
        for (_, h) in hashers.iter_mut() {
            h.update(&buf[..n]);
        }
        done += n as u64;
        rep.report(done, total, "Reading the file");
    }
    rep.report(total, total, "Done");
    Ok(hashers.drain(..).map(|(a, h)| (a, h.hex())).collect())
}

#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Signature {
    /// Valid, NotSigned, HashMismatch, NotTrusted, UnknownError, ...
    pub status: String,
    pub message: String,
    pub signer: String,
    pub issuer: String,
    pub expires: String,
}

/// Authenticode signature of an .exe, .msi, .dll and similar, as Windows reports it.
pub fn signature(path: &str) -> Result<Signature, String> {
    let script = r#"$ErrorActionPreference='Stop'
$s = Get-AuthenticodeSignature -LiteralPath $env:FILES_ARG_PATH
$c = $s.SignerCertificate
[pscustomobject]@{
  status = [string]$s.Status
  message = [string]$s.StatusMessage
  signer = if ($c) { $c.Subject } else { '' }
  issuer = if ($c) { $c.Issuer } else { '' }
  expires = if ($c) { $c.NotAfter.ToString('yyyy-MM-dd') } else { '' }
} | ConvertTo-Json -Compress"#;
    let out = super::powershell(script, &[("FILES_ARG_PATH", path)])?;
    serde_json::from_str(&out).map_err(|e| format!("Couldn't read the signature result: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hashes() {
        let p = std::env::temp_dir().join(format!("files-hash-{}.txt", std::process::id()));
        std::fs::write(&p, b"abc").unwrap();
        let algos: Vec<String> = ALGOS.iter().map(|s| s.to_string()).collect();
        let r = hash_file(p.to_str().unwrap(), &algos, &AtomicBool::new(false), &mut Reporter::new(None, 0)).unwrap();
        assert_eq!(r["md5"], "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(r["sha1"], "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(r["sha256"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(r["sha512"].starts_with("ddaf35a193617aba"));
        std::fs::remove_file(p).ok();
    }

    #[test]
    fn cancel_stops() {
        let p = std::env::temp_dir().join(format!("files-hash-c-{}.bin", std::process::id()));
        std::fs::write(&p, vec![0u8; 3 << 20]).unwrap();
        let r = hash_file(p.to_str().unwrap(), &["sha256".into()], &AtomicBool::new(true), &mut Reporter::new(None, 0));
        assert!(r.is_err());
        std::fs::remove_file(p).ok();
    }
}
