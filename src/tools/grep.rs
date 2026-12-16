//! Search inside files: walks a folder, reads text files (UTF-8, UTF-16 or the ANSI code page) and the text of
//! Word, Excel, PowerPoint and OpenDocument files, and streams matching files with their first matching line.
//! Binaries and files over the size limit are skipped. Runs with several reader threads and can be stopped.

use super::jobs::cancelled;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

#[derive(Deserialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    pub root: String,
    pub query: String,
    pub case_sensitive: bool,
    /// "" (any text), "text", "docs", "logs" or "scripts".
    pub kind: String,
    /// Bytes; 0 = no limit.
    pub min_size: u64,
    pub max_size: u64,
    /// Milliseconds since 1970; 0 = any date.
    pub modified_after: f64,
    pub show_hidden: bool,
    /// Also read files that are only in the cloud, which downloads them.
    pub include_cloud: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub modified: f64,
    pub created: f64,
    pub hidden: bool,
    pub system: bool,
    pub readonly: bool,
    pub link: bool,
    /// The first matching line, shortened around the match.
    pub line: String,
    /// Its line number (paragraph number in documents).
    pub line_no: u64,
    /// How many lines match.
    pub count: u64,
}

#[derive(Serialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub scanned: u64,
    pub matched: u64,
    pub skipped: u64,
    /// Text files and documents that are only in the cloud and were left out, and their size.
    pub cloud: u64,
    pub cloud_bytes: u64,
    pub cancelled: bool,
    /// Stopped at the result limit.
    pub limited: bool,
    pub ms: u64,
}

const MAX_TEXT: u64 = 25 * 1024 * 1024;
const MAX_DOC: u64 = 60 * 1024 * 1024;
const MAX_HITS: u64 = 5000;
const SKIP_DIRS: [&str; 6] = ["node_modules", ".git", "$recycle.bin", "system volume information", "winsxs", "__pycache__"];
const DOCS: [&str; 6] = ["docx", "xlsx", "pptx", "odt", "ods", "odp"];
const TEXT: &[&str] = &["txt", "md", "markdown", "csv", "tsv", "json", "jsonc", "xml", "yaml", "yml", "ini", "cfg", "conf", "config", "toml", "html", "htm", "css", "scss", "svg", "rtf", "properties", "env", "reg", "inf", "nfo", "sub", "srt", "tex"];
const LOGS: &[&str] = &["log", "out", "err", "trace", "etl.txt"];
const SCRIPTS: &[&str] = &["ps1", "psm1", "psd1", "bat", "cmd", "sh", "bash", "zsh", "py", "js", "mjs", "cjs", "ts", "tsx", "jsx", "vue", "rs", "go", "cs", "vb", "vbs", "java", "kt", "c", "h", "cpp", "hpp", "cc", "sql", "php", "rb", "pl", "lua", "r", "swift", "ahk", "au3", "kql", "tf", "dockerfile", "makefile", "gradle", "csproj", "sln", "vcxproj"];

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Whether the file's type is wanted (before reading it).
fn wanted(p: &Path, kind: &str) -> bool {
    let e = ext_of(p);
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    match kind {
        "docs" => DOCS.contains(&e.as_str()),
        "text" => TEXT.contains(&e.as_str()),
        // Rotated logs too: app.log.1, app.log.2026-12-01
        "logs" => LOGS.contains(&e.as_str()) || name.contains(".log."),
        "scripts" => SCRIPTS.contains(&e.as_str()) || SCRIPTS.contains(&name.as_str()),
        _ => true,
    }
}

/// Text from bytes: UTF-16 (with its mark), UTF-8, or else the Windows ANSI code page (Western: æøå).
/// None for binaries.
fn decode(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let w: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return Some(String::from_utf16_lossy(&w));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let w: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return Some(String::from_utf16_lossy(&w));
    }
    let head = &bytes[..bytes.len().min(8192)];
    if head.contains(&0) {
        return None;
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(body) {
        Ok(s) => Some(s.to_string()),
        // A cut-off character at the end of a big file is still UTF-8.
        Err(e) if e.error_len().is_none() => Some(String::from_utf8_lossy(body).into_owned()),
        Err(_) => Some(body.iter().map(|&b| cp1252(b)).collect()),
    }
}

fn cp1252(b: u8) -> char {
    const HIGH: [char; 32] = ['€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ'];
    if (0x80..0xA0).contains(&b) {
        HIGH[(b - 0x80) as usize]
    } else {
        b as char
    }
}

/// The text of an Office or OpenDocument file, one paragraph (or cell) per line.
fn doc_text(p: &Path) -> Option<String> {
    let f = std::fs::File::open(p).ok()?;
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).ok()?;
    let e = ext_of(p);
    let mut names: Vec<String> = z
        .file_names()
        .filter(|n| match e.as_str() {
            "docx" => *n == "word/document.xml" || n.starts_with("word/header") || n.starts_with("word/footer") || *n == "word/footnotes.xml",
            "xlsx" => *n == "xl/sharedStrings.xml",
            "pptx" => n.starts_with("ppt/slides/slide") && n.ends_with(".xml"),
            _ => *n == "content.xml",
        })
        .map(String::from)
        .collect();
    // Slides in order: slide2 before slide10.
    names.sort_by_key(|n| (n.len(), n.clone()));
    let mut out = String::new();
    for n in names {
        let mut xml = String::new();
        if std::io::Read::read_to_string(&mut z.by_name(&n).ok()?, &mut xml).is_err() {
            continue;
        }
        out.push_str(&xml_text(&xml));
        out.push('\n');
    }
    Some(out)
}

/// Strips XML tags, with a line break after each paragraph, table cell or shared string.
fn xml_text(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() / 3);
    let mut rest = xml;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('>') else { break };
        let tag = &rest[i + 1..i + j];
        if matches!(tag, "/w:p" | "/a:p" | "/si" | "/text:p" | "/text:h" | "w:br/" | "w:tab/" | "/w:tc" | "/table:table-cell") || tag.starts_with("w:br ") {
            out.push(if tag.contains("tab") || tag.ends_with("tc") || tag.ends_with("cell") { '\t' } else { '\n' });
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// The line shortened to about 160 characters around the match.
fn snippet(line: &str, at: usize) -> String {
    let chars: Vec<char> = line.trim_end().chars().collect();
    let pos = line[..at.min(line.len())].chars().count();
    let start = pos.saturating_sub(60);
    let end = (start + 160).min(chars.len());
    let mut s: String = chars[start..end].iter().collect::<String>().replace('\t', " ");
    s = s.trim().to_string();
    if start > 0 {
        s = format!("…{s}");
    }
    if end < chars.len() {
        s.push('…');
    }
    s
}

/// Finds the query in `text`: (first line number, its snippet, matching line count).
fn find(text: &str, query: &str, case_sensitive: bool) -> Option<(u64, String, u64)> {
    let mut first = None;
    let mut count = 0;
    for (i, line) in text.lines().enumerate() {
        let at = if case_sensitive { line.find(query) } else { lower_find(line, query) };
        if let Some(at) = at {
            count += 1;
            if first.is_none() {
                first = Some((i as u64 + 1, snippet(line, at)));
            }
        }
    }
    first.map(|(n, s)| (n, s, count))
}

/// Case-insensitive find; returns the byte offset in `line`. `query` is already lower case.
fn lower_find(line: &str, query: &str) -> Option<usize> {
    if line.is_ascii() {
        let l = line.to_ascii_lowercase();
        return l.find(query);
    }
    // Map each char's lower-case form back to its byte offset in the original line.
    let mut low = String::with_capacity(line.len());
    let mut map = Vec::with_capacity(line.len());
    for (b, c) in line.char_indices() {
        for lc in c.to_lowercase() {
            let start = low.len();
            low.push(lc);
            map.extend(std::iter::repeat(b).take(low.len() - start));
        }
    }
    low.find(query).map(|i| map.get(i).copied().unwrap_or(0))
}

fn millis(t: std::io::Result<std::time::SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

#[cfg(windows)]
fn attrs(md: &std::fs::Metadata) -> u32 {
    std::os::windows::fs::MetadataExt::file_attributes(md)
}
#[cfg(not(windows))]
fn attrs(_: &std::fs::Metadata) -> u32 {
    0
}

enum Skip {
    Unreadable,
    Cloud,
}

/// Reads and matches one file.
fn check(p: &Path, md: &std::fs::Metadata, o: &Options, query: &str) -> Result<Option<Hit>, Skip> {
    let is_doc = DOCS.contains(&ext_of(p).as_str());
    if md.len() > if is_doc { MAX_DOC } else { MAX_TEXT } {
        return Err(Skip::Unreadable);
    }
    if crate::cloud::only(md) {
        // Only types that hold text are worth a download; pictures and programs would be skipped after it anyway.
        if !["text", "docs", "logs", "scripts"].iter().any(|k| wanted(p, k)) {
            return Err(Skip::Unreadable);
        }
        if !o.include_cloud {
            return Err(Skip::Cloud);
        }
    }
    let text = if is_doc { doc_text(p) } else { std::fs::read(p).ok().and_then(|b| decode(&b)) }.ok_or(Skip::Unreadable)?;
    let Some((line_no, line, count)) = find(&text, query, o.case_sensitive) else { return Ok(None) };
    let a = attrs(md);
    Ok(Some(Hit {
        name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        path: p.to_string_lossy().into_owned(),
        dir: false,
        size: md.len(),
        modified: millis(md.modified()),
        created: millis(md.created()),
        hidden: a & 0x2 != 0,
        system: a & 0x4 != 0,
        readonly: a & 0x1 != 0,
        link: false,
        line,
        line_no,
        count,
    }))
}

/// Searches `o.root`. `progress(scanned, folder)` and `hits(batch)` are called about ten times a second.
pub fn search(o: &Options, flag: &AtomicBool, progress: &mut dyn FnMut(u64, &str), hits: &mut dyn FnMut(Vec<Hit>)) -> Result<Summary, String> {
    let query = if o.case_sensitive { o.query.trim().to_string() } else { o.query.trim().to_lowercase() };
    if query.is_empty() {
        return Err("Type what to look for.".into());
    }
    let root = PathBuf::from(&o.root);
    if !root.is_dir() {
        return Err(format!("Files can't find the folder “{}”.", o.root));
    }
    let start = Instant::now();
    let scanned = AtomicU64::new(0);
    let skipped = AtomicU64::new(0);
    let matched = AtomicU64::new(0);
    let (cloud, cloud_bytes) = (AtomicU64::new(0), AtomicU64::new(0));
    let folder = Mutex::new(String::new());
    let (work_tx, work_rx) = mpsc::sync_channel::<(PathBuf, std::fs::Metadata)>(4096);
    let work_rx = Mutex::new(work_rx);
    let (hit_tx, hit_rx) = mpsc::channel::<Hit>();
    let stop = || cancelled(flag) || matched.load(Ordering::Relaxed) >= MAX_HITS;
    let mut sum = Summary::default();
    std::thread::scope(|sc| {
        // The walker: folders breadth-first, files that pass the filters go to the readers.
        sc.spawn(|| {
            // Owned here, so the readers see the end of the work when the walker stops.
            let work_tx = work_tx;
            let mut queue = VecDeque::from([root.clone()]);
            while let Some(dir) = queue.pop_front() {
                if stop() {
                    break;
                }
                *folder.lock().unwrap_or_else(|e| e.into_inner()) = dir.to_string_lossy().into_owned();
                let Ok(rd) = std::fs::read_dir(&dir) else { continue };
                for e in rd.flatten() {
                    let Ok(ft) = e.file_type() else { continue };
                    let Ok(md) = e.metadata() else { continue };
                    if !o.show_hidden && attrs(&md) & 0x6 != 0 {
                        continue;
                    }
                    let path = e.path();
                    if ft.is_dir() {
                        let name = e.file_name().to_string_lossy().to_lowercase();
                        if !ft.is_symlink() && !SKIP_DIRS.contains(&name.as_str()) {
                            queue.push_back(path);
                        }
                        continue;
                    }
                    if !wanted(&path, &o.kind)
                        || (o.min_size > 0 && md.len() < o.min_size)
                        || (o.max_size > 0 && md.len() > o.max_size)
                        || (o.modified_after > 0.0 && millis(md.modified()) < o.modified_after)
                    {
                        continue;
                    }
                    if work_tx.send((path, md)).is_err() || stop() {
                        return;
                    }
                }
            }
            drop(work_tx);
        });
        // Readers.
        for _ in 0..4 {
            let hit_tx = hit_tx.clone();
            let (work_rx, scanned, skipped, matched, query, cloud, cloud_bytes) = (&work_rx, &scanned, &skipped, &matched, &query, &cloud, &cloud_bytes);
            sc.spawn(move || loop {
                let next = work_rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok((p, md)) = next else { break };
                if stop() {
                    continue; // drain so the walker isn't stuck
                }
                match check(&p, &md, o, query) {
                    Ok(Some(h)) => {
                        matched.fetch_add(1, Ordering::Relaxed);
                        let _ = hit_tx.send(h);
                    }
                    Ok(None) => {}
                    Err(Skip::Unreadable) => {
                        skipped.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(Skip::Cloud) => {
                        cloud.fetch_add(1, Ordering::Relaxed);
                        cloud_bytes.fetch_add(md.len(), Ordering::Relaxed);
                        continue;
                    }
                }
                scanned.fetch_add(1, Ordering::Relaxed);
            });
        }
        drop(hit_tx);
        // This thread sends progress and results in batches until the readers are done.
        let mut batch = Vec::new();
        let mut last = Instant::now();
        loop {
            match hit_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(h) => batch.push(h),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if last.elapsed() >= Duration::from_millis(120) {
                last = Instant::now();
                if !batch.is_empty() {
                    hits(std::mem::take(&mut batch));
                }
                let f = folder.lock().unwrap_or_else(|e| e.into_inner()).clone();
                progress(scanned.load(Ordering::Relaxed), &f);
            }
        }
        if !batch.is_empty() {
            hits(batch);
        }
    });
    sum.scanned = scanned.load(Ordering::Relaxed);
    sum.skipped = skipped.load(Ordering::Relaxed);
    sum.cloud = cloud.load(Ordering::Relaxed);
    sum.cloud_bytes = cloud_bytes.load(Ordering::Relaxed);
    sum.matched = matched.load(Ordering::Relaxed);
    sum.cancelled = cancelled(flag);
    sum.limited = sum.matched >= MAX_HITS;
    sum.ms = start.elapsed().as_millis() as u64;
    progress(sum.scanned, "");
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_finds() {
        assert_eq!(decode(b"hello\nworld").as_deref(), Some("hello\nworld"));
        assert!(decode(b"MZ\0\0binary").is_none());
        assert_eq!(decode(&[0x62, 0xE6, 0x72]).as_deref(), Some("bær")); // ANSI
        assert_eq!(decode(&[0xFF, 0xFE, b'h', 0, b'i', 0]).as_deref(), Some("hi"));
        let (n, line, c) = find("one\nTwo Blåbær here\nblåbær again", "blåbær", false).unwrap();
        assert_eq!((n, c), (2, 2));
        assert_eq!(line, "Two Blåbær here");
        assert!(find("abc", "ABC", true).is_none());
        assert_eq!(lower_find("ÆØÅ Fejl", "fejl"), Some(7));
    }

    #[test]
    fn reads_word_text() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>Første &amp; linje</w:t></w:r></w:p><w:p><w:r><w:t>Anden</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(xml_text(xml).lines().collect::<Vec<_>>(), vec!["Første & linje", "Anden"]);
    }

    #[test]
    fn searches_a_folder_and_streams() {
        let d = std::env::temp_dir().join(format!("files-grep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub").join("node_modules")).unwrap();
        for i in 0..300 {
            std::fs::write(d.join("sub").join(format!("f{i}.log")), format!("line\nERROR {i} disk full\n")).unwrap();
        }
        std::fs::write(d.join("a.ps1"), "Write-Host 'disk full'").unwrap();
        std::fs::write(d.join("bin.dat"), b"disk full\0\0\0").unwrap();
        std::fs::write(d.join("sub").join("node_modules").join("x.log"), "disk full").unwrap();
        let flag = AtomicBool::new(false);
        let mut got = Vec::new();
        let o = Options { root: d.to_string_lossy().into(), query: "DISK FULL".into(), ..Default::default() };
        let s = search(&o, &flag, &mut |_, _| {}, &mut |b| got.extend(b)).unwrap();
        assert_eq!(s.matched, 301);
        assert_eq!(got.len(), 301);
        assert!(got.iter().any(|h| h.name == "f7.log" && h.line == "ERROR 7 disk full" && h.line_no == 2));
        let o2 = Options { kind: "scripts".into(), ..o.clone() };
        let mut got2 = Vec::new();
        search(&o2, &flag, &mut |_, _| {}, &mut |b| got2.extend(b)).unwrap();
        assert_eq!(got2.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), vec!["a.ps1"]);
        // Only in the cloud: counted, not read, unless asked for. Types without text are never fetched.
        #[cfg(windows)]
        {
            crate::cloud::mark(&d.join("a.ps1"), true);
            crate::cloud::mark(&d.join("bin.dat"), true);
            let s = search(&o, &flag, &mut |_, _| {}, &mut |_| {}).unwrap();
            assert_eq!((s.matched, s.cloud, s.cloud_bytes), (300, 1, 22));
            let s = search(&Options { include_cloud: true, ..o.clone() }, &flag, &mut |_, _| {}, &mut |_| {}).unwrap();
            assert_eq!((s.matched, s.cloud), (301, 0));
        }
        flag.store(true, Ordering::Relaxed);
        let s3 = search(&o, &flag, &mut |_, _| {}, &mut |_| {}).unwrap();
        assert!(s3.cancelled);
        let _ = std::fs::remove_dir_all(&d);
    }
}
