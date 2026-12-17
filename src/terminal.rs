//! A terminal in a folder as administrator (Windows asks via UAC), or PowerShell as a saved identity
//! (network access as that account, local files as you, like `runas /netonly` and the identity tabs).

use crate::tools::robojobs::encode_command;

/// A PowerShell string literal.
fn ps_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The PowerShell that goes to `path` and names the window.
fn start_script(path: &str, title: &str) -> String {
    format!("$Host.UI.RawUI.WindowTitle = {}; Set-Location -LiteralPath {}", ps_str(title), ps_str(path))
}

/// Opens a terminal in `path` as administrator: your own account through Windows' Yes/No, or another account from Files'
/// sign-in window (PowerShell then, as Windows Terminal belongs to you). Ok(false) when you said no.
pub fn as_admin(path: &str, auth: &crate::elevate::Auth) -> Result<bool, String> {
    if !matches!(auth, crate::elevate::Auth::Me) {
        let enc = encode_command(&start_script(path, "Administrator: PowerShell"));
        return match crate::elevate::run(auth, crate::elevate::Job::Window { file: "powershell.exe", args: &format!("-NoExit -EncodedCommand {enc}") }) {
            Ok(_) => Ok(true),
            Err(e) if e.starts_with("CANCELLED:") => Ok(false),
            Err(e) => Err(e),
        };
    }
    as_me(path)
}

#[cfg(windows)]
fn as_me(path: &str) -> Result<bool, String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    const SW_SHOWNORMAL: i32 = 1;
    let run = |file: &str, args: &str| -> Result<(), i32> {
        let (verb, f, a) = (crate::wide("runas"), crate::wide(file), crate::wide(args));
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), f.as_ptr(), a.as_ptr(), std::ptr::null(), SW_SHOWNORMAL) } as isize;
        if r > 32 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(r as i32))
        }
    };
    // Windows Terminal takes the folder itself; quotes around it keep spaces (a trailing \ would escape the quote).
    let dir = path.trim_end_matches('\\');
    let dir = if dir.ends_with(':') { format!("{dir}\\.") } else { dir.to_string() };
    match run("wt.exe", &format!("-d \"{dir}\"")) {
        Ok(()) => return Ok(true),
        Err(1223) => return Ok(false), // UAC: No
        Err(_) => {}
    }
    let enc = encode_command(&start_script(path, "Administrator: PowerShell"));
    match run("powershell.exe", &format!("-NoExit -EncodedCommand {enc}")) {
        Ok(()) => Ok(true),
        Err(1223) => Ok(false),
        Err(code) => Err(format!("Windows couldn't start the terminal: {}", std::io::Error::from_raw_os_error(code))),
    }
}

/// Opens PowerShell in `path` with `qualified`'s network credentials.
#[cfg(windows)]
pub fn as_identity(path: &str, qualified: &str, password: &str, name: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CreateProcessWithLogonW, CREATE_NEW_CONSOLE, CREATE_UNICODE_ENVIRONMENT, LOGON_NETCREDENTIALS_ONLY, PROCESS_INFORMATION, STARTUPINFOW};
    let (domain, user) = match qualified.split_once('\\') {
        Some((d, u)) => (d.to_string(), u.to_string()),
        None => (String::new(), qualified.to_string()),
    };
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let exe = format!("{sys}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let enc = encode_command(&start_script(path, &format!("PowerShell as {name} ({qualified})")));
    let mut cmd = crate::wide(&format!("\"{exe}\" -NoExit -EncodedCommand {enc}"));
    let (u, d, mut p, app) = (crate::wide(&user), crate::wide(&domain), crate::wide(password), crate::wide(&exe));
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        CreateProcessWithLogonW(
            u.as_ptr(),
            if domain.is_empty() { std::ptr::null() } else { d.as_ptr() },
            p.as_ptr(),
            LOGON_NETCREDENTIALS_ONLY,
            app.as_ptr(),
            cmd.as_mut_ptr(),
            CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    } != 0;
    let e = std::io::Error::last_os_error();
    p.iter_mut().for_each(|c| *c = 0);
    if !ok {
        return Err(format!("Windows couldn't start PowerShell as {qualified}: {e}"));
    }
    unsafe {
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
    }
    Ok(())
}

#[cfg(not(windows))]
fn as_me(_: &str) -> Result<bool, String> {
    Err("Needs Windows.".into())
}
#[cfg(not(windows))]
pub fn as_identity(_: &str, _: &str, _: &str, _: &str) -> Result<(), String> {
    Err("Needs Windows.".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_paths_for_powershell() {
        assert_eq!(super::start_script(r"C:\it's here", "T"), r"$Host.UI.RawUI.WindowTitle = 'T'; Set-Location -LiteralPath 'C:\it''s here'");
    }
}
