//! Long path checker: finds paths over Windows' 260-character limit and names that Windows tools trip over
//! (trailing space or dot, reserved names like CON, characters Windows doesn't allow), before a copy fails on them.
//! With a destination it also checks how long each path becomes there.

use super::jobs::{cancelled, Reporter};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

/// Longest path File Explorer and most programs handle (260 including the closing zero).
pub const LIMIT: usize = 259;
const MAX_FINDINGS: usize = 5000;

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub path: String,
    pub dir: bool,
    /// Characters in the path as it is now.
    pub len: usize,
    /// Characters it would have in the destination (0 = no destination given).
    pub dest_len: usize,
    /// "long", "dest", "name", "trailing", "reserved", "chars"
    pub problems: Vec<String>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub findings: Vec<Finding>,
    pub scanned: u64,
    pub longest: usize,
    pub partial: bool,
    /// More findings than shown.
    pub more: bool,
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// What's wrong with one name (a single path part).
pub fn name_problems(name: &str) -> Vec<&'static str> {
    let mut out = vec![];
    if units(name) > 255 {
        out.push("name");
    }
    if name.ends_with(' ') || name.ends_with('.') {
        out.push("trailing");
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0');
    if reserved {
        out.push("reserved");
    }
    if name.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 32) {
        out.push("chars");
    }
    out
}

/// Scans `root`. `dest` (optional) is a folder the root folder would be copied into.
pub fn scan(root: &str, dest: &str, flag: &AtomicBool, rep: &mut Reporter) -> Result<Summary, String> {
    let root_p = PathBuf::from(root);
    if !root_p.is_dir() {
        return Err(format!("“{root}” isn't a folder Files can open."));
    }
    let root_s = root.trim_end_matches(['\\', '/']).to_string();
    // In the destination the root folder keeps its name: dest\<root name>\...
    let dest_base = if dest.trim().is_empty() {
        None
    } else {
        let name = root_p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let d = dest.trim().trim_end_matches(['\\', '/']);
        Some(if name.is_empty() { d.to_string() } else { format!("{d}\\{name}") })
    };
    let mut sum = Summary { findings: vec![], scanned: 0, longest: 0, partial: false, more: false };
    let mut stack: Vec<PathBuf> = vec![root_p];
    while let Some(dir) = stack.pop() {
        if cancelled(flag) {
            sum.partial = true;
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let s = p.to_string_lossy().into_owned();
            let ft = e.file_type().ok();
            // Junctions and links aren't followed (they can loop, and copies don't follow them either).
            let is_dir = ft.is_some_and(|t| t.is_dir() && !t.is_symlink());
            sum.scanned += 1;
            if sum.scanned % 500 == 0 {
                rep.report(sum.scanned, 0, &s);
            }
            let len = units(&s);
            sum.longest = sum.longest.max(len);
            let name = e.file_name().to_string_lossy().into_owned();
            let mut problems: Vec<String> = name_problems(&name).into_iter().map(String::from).collect();
            if len > LIMIT {
                problems.insert(0, "long".into());
            }
            let dest_len = match &dest_base {
                Some(b) => units(b) + units(&s) - units(&root_s),
                None => 0,
            };
            if dest_len > LIMIT && len <= LIMIT {
                problems.insert(0, "dest".into());
            }
            if !problems.is_empty() {
                if sum.findings.len() < MAX_FINDINGS {
                    sum.findings.push(Finding { path: s, dir: is_dir, len, dest_len, problems });
                } else {
                    sum.more = true;
                }
            }
            if is_dir {
                stack.push(p);
            }
        }
    }
    sum.findings.sort_by(|a, b| b.len.max(b.dest_len).cmp(&a.len.max(a.dest_len)));
    rep.report(sum.scanned, sum.scanned, "");
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(name_problems("report.docx").is_empty());
        assert_eq!(name_problems("CON"), vec!["reserved"]);
        assert_eq!(name_problems("com1.txt"), vec!["reserved"]);
        assert!(name_problems("COM0").is_empty());
        assert!(name_problems("Console").is_empty());
        assert_eq!(name_problems("end. "), vec!["trailing"]);
        assert_eq!(name_problems("a?b"), vec!["chars"]);
        assert_eq!(name_problems(&"x".repeat(256)), vec!["name"]);
    }

    #[test]
    fn finds_long_paths_and_destination_lengths() {
        let d = std::env::temp_dir().join(format!("files-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // About 240 characters deep, so it fits now but not inside a long destination.
        let mut p = d.join("Root");
        while p.to_string_lossy().len() < 200 {
            p = p.join("abcdefghij");
        }
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("file.txt"), b"x").unwrap();
        let root = d.join("Root").to_string_lossy().into_owned();
        let flag = AtomicBool::new(false);
        let s = scan(&root, "", &flag, &mut Reporter::new(None, 0)).unwrap();
        assert!(s.findings.is_empty(), "{:?}", s.findings);
        let dest = format!("D:\\{}", "y".repeat(150));
        let s = scan(&root, &dest, &flag, &mut Reporter::new(None, 0)).unwrap();
        let f = s.findings.iter().find(|f| f.path.ends_with("file.txt")).expect("file.txt is too long in the destination");
        assert_eq!(f.problems, vec!["dest"]);
        assert!(f.dest_len > LIMIT && f.len <= LIMIT);
        let _ = std::fs::remove_dir_all(&d);
    }
}
