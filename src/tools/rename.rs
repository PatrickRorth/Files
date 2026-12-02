//! Tool 5: bulk rename. Checks the whole batch first, then renames through temporary names so swaps
//! (a→b, b→a) and case-only changes work, and puts everything back if any step fails.

use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Pair {
    pub path: String,
    pub new_name: String,
}

fn key(p: &std::path::Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Renames every pair; returns the new paths in the same order. Unchanged names are kept as they are.
pub fn rename_many(pairs: &[Pair]) -> Result<Vec<String>, String> {
    let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
    let sources: HashSet<String> = pairs.iter().map(|p| key(std::path::Path::new(&p.path))).collect();
    let mut targets = HashSet::new();
    let mut out = Vec::new();
    for p in pairs {
        crate::check_name(&p.new_name).map_err(|e| format!("“{}”: {e}", p.new_name))?;
        let src = PathBuf::from(&p.path);
        if !src.exists() {
            return Err(format!("“{}” is no longer there. Refresh and try again.", src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        }
        let parent = src.parent().ok_or("A drive can't be renamed.")?.to_path_buf();
        let dst = parent.join(p.new_name.trim());
        if !targets.insert(key(&dst)) {
            return Err(format!("Two items would both be called “{}”.", p.new_name.trim()));
        }
        // A name already taken by something outside this batch blocks the rename.
        if dst.exists() && !sources.contains(&key(&dst)) {
            return Err(format!("There is already an item named “{}” in that folder.", p.new_name.trim()));
        }
        out.push(dst.to_string_lossy().into_owned());
        if src.as_os_str() != dst.as_os_str() {
            plan.push((src, dst));
        }
    }
    if plan.is_empty() {
        return Ok(out);
    }
    let tag = std::process::id();
    let temps: Vec<PathBuf> = plan
        .iter()
        .enumerate()
        .map(|(i, (src, _))| src.parent().unwrap().join(format!(".files-rename-{tag}-{i}.tmp")))
        .collect();
    // Phase 1: everything to a temporary name.
    for i in 0..plan.len() {
        if let Err(e) = fs::rename(&plan[i].0, &temps[i]) {
            for j in (0..i).rev() {
                let _ = fs::rename(&temps[j], &plan[j].0);
            }
            return Err(format!("Couldn't rename “{}”: {}", plan[i].0.display(), crate::friendly(e)));
        }
    }
    // Phase 2: temporary name to the final name.
    for i in 0..plan.len() {
        if let Err(e) = fs::rename(&temps[i], &plan[i].1) {
            for j in (0..i).rev() {
                let _ = fs::rename(&plan[j].1, &temps[j]);
            }
            for j in 0..plan.len() {
                let _ = fs::rename(&temps[j], &plan[j].0);
            }
            return Err(format!("Couldn't rename to “{}”: {}. Nothing was changed.", plan[i].1.display(), crate::friendly(e)));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("files-ren-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn pair(d: &std::path::Path, from: &str, to: &str) -> Pair {
        Pair { path: d.join(from).to_string_lossy().into_owned(), new_name: to.into() }
    }

    #[test]
    fn swap_case_and_numbering() {
        let d = dir("ok");
        fs::write(d.join("a.txt"), "A").unwrap();
        fs::write(d.join("b.txt"), "B").unwrap();
        fs::write(d.join("c.txt"), "C").unwrap();
        rename_many(&[pair(&d, "a.txt", "b.txt"), pair(&d, "b.txt", "a.txt"), pair(&d, "c.txt", "C.TXT")]).unwrap();
        assert_eq!(fs::read_to_string(d.join("a.txt")).unwrap(), "B");
        assert_eq!(fs::read_to_string(d.join("b.txt")).unwrap(), "A");
        let names: Vec<String> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.contains(&"C.TXT".to_string()), "{names:?}");
        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn blocks_conflicts_and_bad_names() {
        let d = dir("bad");
        fs::write(d.join("a.txt"), "A").unwrap();
        fs::write(d.join("b.txt"), "B").unwrap();
        fs::write(d.join("taken.txt"), "T").unwrap();
        assert!(rename_many(&[pair(&d, "a.txt", "taken.txt")]).is_err());
        assert!(rename_many(&[pair(&d, "a.txt", "x.txt"), pair(&d, "b.txt", "X.txt")]).is_err());
        assert!(rename_many(&[pair(&d, "a.txt", "bad:name.txt")]).is_err());
        // Nothing moved
        assert!(d.join("a.txt").exists() && d.join("b.txt").exists());
        fs::remove_dir_all(&d).ok();
    }
}
