//! Tool 8: permissions. Reads owner and access rules with PowerShell's Get-Acl and puts them in plain words.

use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct RawRule {
    who: String,
    #[serde(rename = "type")]
    kind: String,
    rights: String,
    inherited: bool,
    applies: String,
    propagation: String,
}

#[derive(Deserialize)]
struct RawAcl {
    owner: String,
    #[serde(rename = "inheritanceOn")]
    inheritance_on: bool,
    rules: Vec<RawRule>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub who: String,
    pub allow: bool,
    /// Plain words: "Full control", "Modify", "Read & execute", ...
    pub rights: String,
    pub inherited: bool,
    pub applies: String,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Acl {
    pub owner: String,
    pub inheritance_on: bool,
    pub is_dir: bool,
    pub rules: Vec<Rule>,
}

/// FileSystemRights as Windows prints them ("Modify, Synchronize" or a number for generic rights) in plain words.
pub fn rights_words(raw: &str) -> String {
    if let Ok(n) = raw.trim().parse::<i64>() {
        let n = n as u32;
        const GENERIC_ALL: u32 = 0x1000_0000;
        const GENERIC_EXECUTE: u32 = 0x2000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const GENERIC_READ: u32 = 0x8000_0000;
        const DELETE: u32 = 0x0001_0000;
        if n & GENERIC_ALL != 0 {
            return "Full control".into();
        }
        if n & GENERIC_READ != 0 && n & GENERIC_WRITE != 0 && n & GENERIC_EXECUTE != 0 && n & DELETE != 0 {
            return "Modify".into();
        }
        let mut parts = Vec::new();
        if n & GENERIC_READ != 0 {
            parts.push(if n & GENERIC_EXECUTE != 0 { "Read & execute" } else { "Read" });
        } else if n & GENERIC_EXECUTE != 0 {
            parts.push("Execute");
        }
        if n & GENERIC_WRITE != 0 {
            parts.push("Write");
        }
        return if parts.is_empty() { "Special permissions".into() } else { parts.join(", ") };
    }
    let names: Vec<&str> = raw.split(',').map(str::trim).filter(|s| !s.is_empty() && *s != "Synchronize").collect();
    if names.contains(&"FullControl") {
        return "Full control".into();
    }
    let mut out = Vec::new();
    for n in &names {
        out.push(match *n {
            "Modify" => "Modify",
            "ReadAndExecute" => "Read & execute",
            "Read" | "ReadData" => "Read",
            "Write" | "WriteData" => "Write",
            "ListDirectory" => "List folder contents",
            "Delete" => "Delete",
            "ChangePermissions" => "Change permissions",
            "TakeOwnership" => "Take ownership",
            "AppendData" => "Add data",
            "CreateDirectories" => "Create folders",
            "CreateFiles" => "Create files",
            "ExecuteFile" => "Run",
            "ReadAttributes" | "ReadExtendedAttributes" | "ReadPermissions" => "Read details",
            "WriteAttributes" | "WriteExtendedAttributes" => "Change details",
            "DeleteSubdirectoriesAndFiles" => "Delete contents",
            other => other,
        });
    }
    out.dedup();
    if out.is_empty() {
        "Special permissions".into()
    } else {
        out.join(", ")
    }
}

/// Which items a rule covers, worded like Explorer's Advanced Security dialog.
pub fn applies_words(inherit: &str, propagation: &str, is_dir: bool) -> String {
    if !is_dir {
        return "This file".into();
    }
    let ci = inherit.contains("ContainerInherit");
    let oi = inherit.contains("ObjectInherit");
    let only = propagation.contains("InheritOnly");
    match (ci, oi, only) {
        (false, false, _) => "This folder only",
        (true, true, false) => "This folder, subfolders and files",
        (true, false, false) => "This folder and subfolders",
        (false, true, false) => "This folder and files",
        (true, true, true) => "Subfolders and files only",
        (true, false, true) => "Subfolders only",
        (false, true, true) => "Files only",
    }
    .into()
}

pub fn read(path: &str) -> Result<Acl, String> {
    if matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Err(format!("Files can't find “{path}”. Check the spelling and try again."));
    }
    let is_dir = std::path::Path::new(path).is_dir();
    let script = r#"$ErrorActionPreference='Stop'
$a = Get-Acl -LiteralPath $env:FILES_ARG_PATH
[pscustomobject]@{
  owner = [string]$a.Owner
  inheritanceOn = -not $a.AreAccessRulesProtected
  rules = @($a.Access | ForEach-Object { [pscustomobject]@{
    who = [string]$_.IdentityReference
    type = [string]$_.AccessControlType
    rights = [string]$_.FileSystemRights
    inherited = [bool]$_.IsInherited
    applies = [string]$_.InheritanceFlags
    propagation = [string]$_.PropagationFlags } })
} | ConvertTo-Json -Depth 4 -Compress"#;
    let out = super::powershell(script, &[("FILES_ARG_PATH", path)]).map_err(|e| {
        if e.contains("UnauthorizedAccess") || e.to_lowercase().contains("denied") {
            "You don't have permission to see the permissions of this item.".to_string()
        } else {
            e
        }
    })?;
    let raw: RawAcl = serde_json::from_str(&out).map_err(|e| format!("Couldn't read the permissions: {e}"))?;
    Ok(Acl {
        owner: raw.owner,
        inheritance_on: raw.inheritance_on,
        is_dir,
        rules: raw
            .rules
            .into_iter()
            .map(|r| Rule {
                who: r.who,
                allow: r.kind != "Deny",
                rights: rights_words(&r.rights),
                inherited: r.inherited,
                applies: applies_words(&r.applies, &r.propagation, is_dir),
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(rights_words("FullControl"), "Full control");
        assert_eq!(rights_words("Modify, Synchronize"), "Modify");
        assert_eq!(rights_words("ReadAndExecute, Synchronize"), "Read & execute");
        assert_eq!(rights_words("268435456"), "Full control");
        assert_eq!(rights_words("-536805376"), "Modify");
        assert_eq!(rights_words("-1610612736"), "Read & execute");
        assert_eq!(applies_words("ContainerInherit, ObjectInherit", "None", true), "This folder, subfolders and files");
        assert_eq!(applies_words("ContainerInherit, ObjectInherit", "InheritOnly", true), "Subfolders and files only");
        assert_eq!(applies_words("None", "None", false), "This file");
    }

    #[cfg(windows)]
    #[test]
    fn reads_a_real_folder() {
        let d = std::env::temp_dir();
        let acl = read(d.to_str().unwrap()).unwrap();
        assert!(!acl.owner.is_empty());
        assert!(!acl.rules.is_empty());
        assert!(acl.is_dir);
    }

    #[cfg(windows)]
    #[test]
    fn missing_path_gets_a_plain_message() {
        let e = read("C:\\does-not-exist-files-test\\x.txt").unwrap_err();
        assert!(e.starts_with("Files can't find"), "{e}");
    }
}
