//! File tools (see docs/TOOLS-PLAN.md). Each tool keeps its logic here; `main.rs` exposes it as commands.

pub mod acl;
pub mod attrs;
pub mod compare;
pub mod dupes;
pub mod grep;
pub mod hash;
pub mod image;
pub mod jobs;
pub mod locks;
pub mod longpaths;
pub mod names;
pub mod rename;
pub mod robocopy;
pub mod robojobs;
pub mod sizemap;

/// Runs PowerShell hidden and returns its standard output. Values go in through environment
/// variables (`FILES_ARG_*`), so paths never need quoting inside the script.
#[cfg(windows)]
pub fn powershell(script: &str, env: &[(&str, &str)]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Without this PowerShell writes in the old OEM code page, and names like "BEGRÆNSEDE" arrive broken.
    let script = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8\n{script}");
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script]).creation_flags(CREATE_NO_WINDOW);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().map_err(|e| format!("Couldn't start PowerShell: {e}"))?;
    if !out.status.success() {
        return Err(error_message(&String::from_utf8_lossy(&out.stderr)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Just the message from a PowerShell error: "Get-Acl : Cannot find path ..." becomes
/// "Cannot find path ...", without the "At line:" and "+ ~~~" lines after it.
fn error_message(stderr: &str) -> String {
    let first = stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let msg = first.split_once(" : ").map_or(first, |(_, m)| m).trim();
    if msg.is_empty() { "PowerShell reported an error.".into() } else { msg.to_string() }
}

#[cfg(not(windows))]
pub fn powershell(_: &str, _: &[(&str, &str)]) -> Result<String, String> {
    Err("This tool needs Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_error_message() {
        let raw = "Get-Acl : Cannot find path 'C:\\x' because it does not exist.\r\nAt line:2 char:6\r\n+ $a = Get-Acl\r\n";
        assert_eq!(error_message(raw), "Cannot find path 'C:\\x' because it does not exist.");
        assert_eq!(error_message("\r\n"), "PowerShell reported an error.");
    }

    #[cfg(windows)]
    #[test]
    fn keeps_danish_letters() {
        let out = powershell("Write-Output $env:FILES_ARG_TEXT", &[("FILES_ARG_TEXT", "BEGRÆNSEDE æøå")]).unwrap();
        assert_eq!(out, "BEGRÆNSEDE æøå");
    }
}
