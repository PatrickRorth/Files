//! File tools (see docs/TOOLS-PLAN.md). Each tool keeps its logic here; `main.rs` exposes it as commands.

pub mod acl;
pub mod compare;
pub mod dupes;
pub mod hash;
pub mod image;
pub mod jobs;
pub mod locks;
pub mod rename;
pub mod sizemap;

/// Runs PowerShell hidden and returns its standard output. Values go in through environment
/// variables (`FILES_ARG_*`), so paths never need quoting inside the script.
#[cfg(windows)]
pub fn powershell(script: &str, env: &[(&str, &str)]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]).creation_flags(CREATE_NO_WINDOW);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().map_err(|e| format!("Couldn't start PowerShell: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "PowerShell reported an error.".into() } else { err });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(not(windows))]
pub fn powershell(_: &str, _: &[(&str, &str)]) -> Result<String, String> {
    Err("This tool needs Windows.".into())
}
