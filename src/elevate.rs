//! Doing something as administrator, with the account picked in Files' own sign-in window: your own account, a saved
//! identity, or a user name and password typed there.
//!
//! Windows shows its own Yes/No (UAC) after that: an administrator account signed in with a password gets the limited
//! token, and Windows' prompt turns it into the full one. Files doesn't try to get around that.
//!
//! - **Your account**: PowerShell starts elevated straight away (`runas`).
//! - **Another account**: a hidden PowerShell starts as that account (`CreateProcessWithLogonW`, which also checks the
//!   password), and that one starts the elevated PowerShell.
//!
//! The script never touches the disk: the elevated PowerShell gets it over a named pipe that only this run knows,
//! checks it against the SHA-256 on its own command line, runs it, and sends the output back the same way.
//! Typed passwords stay in memory, are wiped after use, and are never on a command line, in a file or in a log.

use serde::Deserialize;
use sha2::{Digest, Sha256};

type Res<T> = Result<T, String>;

/// Who signs in. Errors starting with `SIGNIN:` mean the account didn't work (the window stays open to fix it),
/// `CANCELLED:` means someone said No.
#[derive(Deserialize, Debug)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Auth {
    Me,
    Saved { id: String },
    Other { user: String, password: String },
}

impl Drop for Auth {
    fn drop(&mut self) {
        if let Auth::Other { password, .. } = self {
            zeroize::Zeroize::zeroize(password);
        }
    }
}

/// (user, domain) the way Windows takes them. `PC\admin`, `.\admin` and `admin` are accounts on this PC (or the
/// named domain); `admin@mithjem` is MITHJEM\admin, `admin@mithjem.dk` a domain sign-in name (UPN) as it is.
pub fn split_user(s: &str) -> Res<(String, Option<String>)> {
    let s = s.trim();
    let bad = || Err::<(String, Option<String>), String>("SIGNIN: Type the user name, like PC\\admin or admin@mithjem.".into());
    if let Some((d, u)) = s.split_once('\\') {
        if u.is_empty() || u.contains('\\') {
            return bad();
        }
        return Ok((u.into(), Some(if d.is_empty() { ".".into() } else { d.into() })));
    }
    if let Some((u, d)) = s.split_once('@') {
        if u.is_empty() || d.is_empty() {
            return bad();
        }
        return Ok(if d.contains('.') { (s.into(), None) } else { (u.into(), Some(d.into())) });
    }
    if s.is_empty() {
        return bad();
    }
    Ok((s.into(), Some(".".into())))
}

/// Your account, as `DOMAIN\user`, and whether Windows can make it administrator here.
pub fn me() -> (String, bool) {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let name = match std::env::var("USERDOMAIN") {
        Ok(d) if !d.is_empty() => format!("{d}\\{user}"),
        _ => user,
    };
    (name, crate::install::can_elevate())
}

/// What runs elevated.
pub enum Job<'a> {
    /// A PowerShell script; its output comes back (a thrown error becomes Err).
    Script(&'a str),
    /// A program in a window of its own (a terminal). Doesn't wait for it.
    Window { file: &'a str, args: &'a str },
}

/// Runs `job` as administrator with `auth`. Ok(output) for a script, Ok("") for a window.
pub fn run(auth: &Auth, job: Job) -> Res<String> {
    match job {
        Job::Script(script) => through_pipe(script, |file, args| start(auth, file, args, true, true)),
        Job::Window { file, args } => start(auth, file, args, false, false).map(|_| String::new()),
    }
}

/// Runs `script` in the PowerShell that `launch` starts (and waits for), and returns what it printed.
fn through_pipe(script: &str, launch: impl FnOnce(&str, &str) -> Res<u32>) -> Res<String> {
            let pipe = Pipe::new(script)?;
            let args = format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -EncodedCommand {}", pipe.boot);
            let code = launch("powershell.exe", &args);
            let out = pipe.finish();
            let code = code?;
            match (code, out) {
                (_, Some(o)) => match o.strip_prefix('\u{1}') {
                    Some(e) => Err(e.trim().to_string()),
                    None => Ok(o),
                },
                (87, None) => Err("The administrator step was changed on the way, so it didn't run.".into()),
                (_, None) => Err("The administrator step didn't finish.".into()),
            }
}

/// Starts `file args` elevated and returns its exit code (0 when not waiting).
fn start(auth: &Auth, file: &str, args: &str, hidden: bool, wait: bool) -> Res<u32> {
    match auth {
        Auth::Me => runas(file, args, hidden, wait),
        Auth::Saved { id } => {
            let who = crate::identity::find(id).ok_or("SIGNIN: That saved account was removed.")?;
            let (user, mut password) = crate::identity::vault::read(&crate::identity::target(id)).map_err(|e| format!("SIGNIN: {e}"))?;
            let user = if user.is_empty() { who.qualified() } else { user };
            let r = as_other(&user, &password, file, args, hidden, wait);
            zeroize::Zeroize::zeroize(&mut password);
            r
        }
        Auth::Other { user, password } => as_other(user, password, file, args, hidden, wait),
    }
}

/* ---------- the pipe the script and its output go through ---------- */

struct Pipe {
    /// The bootstrap for -EncodedCommand.
    boot: String,
    #[cfg(windows)]
    name: String,
    #[cfg(windows)]
    worker: Option<std::thread::JoinHandle<Option<Vec<u8>>>>,
}

/// Connects to the pipe, reads the script, checks its hash, runs it, sends the output. Exit 87: wrong hash.
fn boot_script(pipe: &str, hash: &str) -> String {
    format!(
        "$ProgressPreference = 'SilentlyContinue'\n\
         $c = New-Object IO.Pipes.NamedPipeClientStream('.', '{pipe}', [IO.Pipes.PipeDirection]::InOut)\n\
         $c.Connect(30000)\n\
         $r = New-Object IO.BinaryReader($c)\n\
         $b = $r.ReadBytes($r.ReadInt32())\n\
         if (([BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($b)) -replace '-', '') -ne '{hash}') {{ $c.Dispose(); exit 87 }}\n\
         try {{ $o = & ([scriptblock]::Create([Text.Encoding]::UTF8.GetString($b))) | Out-String }} catch {{ $o = [string][char]1 + $_.Exception.Message }}\n\
         $w = [Text.Encoding]::UTF8.GetBytes([string]$o)\n\
         $bw = New-Object IO.BinaryWriter($c)\n\
         $bw.Write([int]$w.Length); $bw.Write($w); $bw.Flush(); $c.WaitForPipeDrain(); $c.Dispose()"
    )
}

#[cfg(windows)]
impl Pipe {
    fn new(script: &str) -> Res<Pipe> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
        use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
        let mut rnd = [0u8; 16];
        getrandom::getrandom(&mut rnd).map_err(|e| e.to_string())?;
        let name = format!("files-admin-{}-{}", std::process::id(), rnd.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let body = script.as_bytes().to_vec();
        let hash: String = Sha256::digest(&body).iter().map(|b| format!("{b:02X}")).collect();
        let h = unsafe {
            CreateNamedPipeW(crate::wide(&format!(r"\\.\pipe\{name}")).as_ptr(), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 1 << 16, 1 << 16, 0, std::ptr::null())
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(format!("Couldn't prepare the administrator step: {}", std::io::Error::last_os_error()));
        }
        let h = h as usize;
        let worker = std::thread::spawn(move || {
            use windows_sys::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GetLastError};
            use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
            use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
            let h = h as windows_sys::Win32::Foundation::HANDLE;
            let write = |b: &[u8]| -> bool {
                let mut done = 0usize;
                while done < b.len() {
                    let mut n = 0u32;
                    if unsafe { WriteFile(h, b[done..].as_ptr(), (b.len() - done).min(1 << 16) as u32, &mut n, std::ptr::null_mut()) } == 0 {
                        return false;
                    }
                    done += n as usize;
                }
                true
            };
            let read = |len: usize| -> Option<Vec<u8>> {
                let mut out = vec![0u8; len];
                let mut done = 0usize;
                while done < len {
                    let mut n = 0u32;
                    if unsafe { ReadFile(h, out[done..].as_mut_ptr(), (len - done) as u32, &mut n, std::ptr::null_mut()) } == 0 || n == 0 {
                        return None;
                    }
                    done += n as usize;
                }
                Some(out)
            };
            let got = (|| {
                if unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) } == 0 && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
                    return None;
                }
                if !write(&(body.len() as i32).to_le_bytes()) || !write(&body) {
                    return None;
                }
                let len = i32::from_le_bytes(read(4)?.try_into().ok()?);
                read(usize::try_from(len).ok()?)
            })();
            unsafe { CloseHandle(h) };
            got
        });
        Ok(Pipe { boot: crate::tools::robojobs::encode_command(&boot_script(&name, &hash)), name, worker: Some(worker) })
    }

    /// The output, once the elevated PowerShell has ended. None if it never answered.
    fn finish(mut self) -> Option<String> {
        let w = self.worker.take()?;
        if !w.is_finished() {
            // It ended without connecting: connect here, so the waiting side lets go.
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, OPEN_EXISTING};
            let c = unsafe { CreateFileW(crate::wide(&format!(r"\\.\pipe\{}", self.name)).as_ptr(), FILE_GENERIC_READ | FILE_GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
            if !c.is_null() && c != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(c) };
            }
        }
        w.join().ok().flatten().map(|b| String::from_utf8_lossy(&b).into_owned())
    }
}

#[cfg(not(windows))]
impl Pipe {
    fn new(_: &str) -> Res<Pipe> {
        Err("Needs Windows.".into())
    }
    fn finish(self) -> Option<String> {
        None
    }
}

/* ---------- starting it ---------- */

/// Your own account: Windows asks Yes/No (or nothing, when Files already runs as administrator).
#[cfg(windows)]
fn runas(file: &str, args: &str, hidden: bool, wait: bool) -> Res<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SW_HIDE, SW_SHOWNORMAL};
    let (verb, f, a) = (crate::wide("runas"), crate::wide(file), crate::wide(args));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    // Owned by the window in front (Files), so Windows' prompt comes up in front instead of blinking in the taskbar.
    info.hwnd = unsafe { GetForegroundWindow() };
    info.lpVerb = verb.as_ptr();
    info.lpFile = f.as_ptr();
    info.lpParameters = a.as_ptr();
    info.nShow = if hidden { SW_HIDE } else { SW_SHOWNORMAL };
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let e = std::io::Error::last_os_error();
        return Err(if e.raw_os_error() == Some(1223) { "CANCELLED: Windows didn't get administrator permission.".into() } else { format!("Windows couldn't start it as administrator: {e}") });
    }
    let mut code = 0u32;
    if !info.hProcess.is_null() {
        unsafe {
            if wait {
                WaitForSingleObject(info.hProcess, INFINITE);
                GetExitCodeProcess(info.hProcess, &mut code);
            }
            CloseHandle(info.hProcess);
        }
    }
    Ok(code)
}

/// The hidden PowerShell that runs as the other account. Exit 4001: not an administrator on this PC; 1223: No.
const RELAY: &str = "$ErrorActionPreference = 'Stop'\n\
if (-not ((whoami /groups) -match 'S-1-5-32-544')) { exit 4001 }\n\
try { $p = Start-Process -FilePath $env:FILES_ELEVATE_FILE -ArgumentList $env:FILES_ELEVATE_ARGS -Verb RunAs -WindowStyle $env:FILES_ELEVATE_SHOW -PassThru } catch { exit 1223 }\n\
if ($env:FILES_ELEVATE_WAIT -eq '1') { $p.WaitForExit(); exit $p.ExitCode }\n\
exit 0";

#[cfg(windows)]
fn as_other(qualified: &str, password: &str, file: &str, args: &str, hidden: bool, wait: bool) -> Res<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CreateProcessWithLogonW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, INFINITE, LOGON_WITH_PROFILE, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY, SW_HIDE};
    if password.is_empty() {
        return Err("SIGNIN: Type the password.".into());
    }
    let (user, domain) = split_user(qualified)?;
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let ps = format!(r"{sys}\System32\WindowsPowerShell\v1.0\powershell.exe");
    // Only what PowerShell needs, so nothing of yours (folders, settings) ends up in the other account's session.
    let mut env: Vec<(String, String)> = ["SystemRoot", "windir", "SystemDrive", "ComSpec", "PATHEXT", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "OS", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "CommonProgramFiles"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    env.extend([
        ("Path".into(), format!(r"{sys}\System32;{sys};{sys}\System32\Wbem;{sys}\System32\WindowsPowerShell\v1.0")),
        ("TEMP".into(), format!(r"{sys}\Temp")),
        ("TMP".into(), format!(r"{sys}\Temp")),
        ("FILES_ELEVATE_RELAY".into(), RELAY.into()),
        ("FILES_ELEVATE_FILE".into(), file.into()),
        ("FILES_ELEVATE_ARGS".into(), args.into()),
        ("FILES_ELEVATE_SHOW".into(), if hidden { "Hidden" } else { "Normal" }.into()),
        ("FILES_ELEVATE_WAIT".into(), if wait { "1" } else { "0" }.into()),
    ]);
    let mut block: Vec<u16> = env.iter().flat_map(|(k, v)| format!("{k}={v}").encode_utf16().chain(Some(0)).collect::<Vec<_>>()).collect();
    block.push(0);
    let mut cmd = crate::wide(&format!("\"{ps}\" -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -Command \"& ([scriptblock]::Create($env:FILES_ELEVATE_RELAY))\""));
    let (u, d, app, cwd) = (crate::wide(&user), domain.as_deref().map(crate::wide), crate::wide(&ps), crate::wide(&format!(r"{sys}\System32")));
    let mut p = crate::wide(password);
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESHOWWINDOW;
    si.wShowWindow = SW_HIDE as u16;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // Lets Windows' prompt, which that PowerShell asks for, come to the front.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let ok = unsafe {
        CreateProcessWithLogonW(
            u.as_ptr(),
            d.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            p.as_ptr(),
            LOGON_WITH_PROFILE,
            app.as_ptr(),
            cmd.as_mut_ptr(),
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            block.as_ptr() as *const _,
            cwd.as_ptr(),
            &si,
            &mut pi,
        )
    } != 0;
    let e = std::io::Error::last_os_error();
    zeroize::Zeroize::zeroize(&mut p);
    if !ok {
        return Err(signin_error(qualified, &e));
    }
    let mut code = 0u32;
    unsafe {
        WaitForSingleObject(pi.hProcess, INFINITE);
        GetExitCodeProcess(pi.hProcess, &mut code);
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
    }
    match code {
        4001 => Err(format!("SIGNIN: {qualified} isn't an administrator on this PC.")),
        1223 => Err("CANCELLED: Windows didn't get administrator permission.".into()),
        c => Ok(c),
    }
}

fn signin_error(who: &str, e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(1326) => "SIGNIN: The user name or password is wrong.".into(),
        Some(1385) => format!("SIGNIN: Windows doesn't let {who} sign in on this PC."),
        Some(1327) | Some(1330) | Some(1331) | Some(1907) | Some(1909) => format!("SIGNIN: Windows refused {who}: the account may be locked, disabled or need a new password."),
        Some(1311) | Some(1355) => "SIGNIN: No sign-in server for that domain can be reached right now.".into(),
        Some(1058) => "Windows' Secondary Logon service is turned off, so Files can't sign in as another account. Use your own account.".into(),
        _ => format!("SIGNIN: Windows couldn't sign in as {who}: {e}"),
    }
}

#[cfg(not(windows))]
fn runas(_: &str, _: &str, _: bool, _: bool) -> Res<u32> {
    Err("Needs Windows.".into())
}
#[cfg(not(windows))]
fn as_other(_: &str, _: &str, _: &str, _: &str, _: bool, _: bool) -> Res<u32> {
    Err("Needs Windows.".into())
}

/* ---------- file changes as administrator ---------- */

/// One change to a file or folder, done as administrator when Windows refused it to you.
#[derive(Deserialize, Debug)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum FileOp {
    NewFolder { path: String },
    NewFile { path: String },
    Rename { path: String, to: String },
    /// For good: an administrator's Recycle Bin isn't yours.
    Delete { path: String },
    Copy { from: String, to: String },
    Move { from: String, to: String },
}

/// Only this PC's own drives: on a network drive the server decides, and an administrator here changes nothing there.
fn check_local(p: &str) -> Res<()> {
    let ok = p.len() >= 3 && p.as_bytes()[0].is_ascii_alphabetic() && &p[1..3] == ":\\" && !crate::recycle::is_remote_path(p);
    if ok { Ok(()) } else { Err(format!("{p} is on a network drive: there, the server decides, and administrator rights on this PC don't help.")) }
}

/// Does the changes in `$ops`, stopping at the first that fails. Names only ever arrive as data (the JSON below), never
/// as script text, so no name can run as a command. Nothing that is already there gets replaced.
const FILE_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$ops = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{OPS}')) | ConvertFrom-Json
foreach ($o in $ops) {
  try {
    switch ($o.op) {
      'newFolder' { if (Test-Path -LiteralPath $o.path) { throw 'It is already there.' }; [void][IO.Directory]::CreateDirectory($o.path) }
      'newFile' { [IO.File]::Open($o.path, [IO.FileMode]::CreateNew).Dispose() }
      'rename' { Rename-Item -LiteralPath $o.path -NewName $o.to }
      'delete' { Remove-Item -LiteralPath $o.path -Recurse -Force }
      default {
        if (Test-Path -LiteralPath $o.to) { throw 'Something with that name is already there, so Files leaves it alone. Copy it yourself to choose what happens.' }
        $mv = $o.op -eq 'move'
        if (Test-Path -LiteralPath $o.from -PathType Container) {
          $a = @($o.from, $o.to, '/E', '/COPY:DAT', '/DCOPY:T', '/R:0', '/W:0', '/NP', '/NJH', '/NJS', '/NFL', '/NDL')
          if ($mv) { $a += '/MOVE' }
          & robocopy.exe @a | Out-Null
          if ($LASTEXITCODE -ge 8) { throw "Robocopy stopped with code $LASTEXITCODE." }
        } elseif ($mv) { Move-Item -LiteralPath $o.from -Destination $o.to } else { Copy-Item -LiteralPath $o.from -Destination $o.to }
      }
    }
  } catch { throw ($o.what + ': ' + $_.Exception.Message) }
}
"#;

/// The PowerShell for these changes, after checking them: only this PC's own drives, and proper new names.
pub fn file_script(ops: &[FileOp]) -> Res<String> {
    use base64::Engine;
    use serde_json::json;
    // A trailing \ would break the quoting PowerShell does for Robocopy.
    let t = |p: &str| if p.len() > 3 { p.trim_end_matches('\\').to_string() } else { p.to_string() };
    let mut list = Vec::new();
    for op in ops {
        let v = match op {
            FileOp::NewFolder { path } => { check_local(path)?; json!({"op": "newFolder", "path": t(path)}) }
            FileOp::NewFile { path } => { check_local(path)?; json!({"op": "newFile", "path": t(path)}) }
            FileOp::Rename { path, to } => {
                check_local(path)?;
                crate::check_name(to)?;
                json!({"op": "rename", "path": t(path), "to": to.trim()})
            }
            FileOp::Delete { path } => { check_local(path)?; json!({"op": "delete", "path": t(path)}) }
            FileOp::Copy { from, to } => { check_local(to)?; json!({"op": "copy", "from": t(from), "to": t(to)}) }
            FileOp::Move { from, to } => { check_local(to)?; check_local(from)?; json!({"op": "move", "from": t(from), "to": t(to)}) }
        };
        let mut v = v;
        v["what"] = json!(what(op));
        list.push(v);
    }
    let data = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&list).map_err(|e| e.to_string())?);
    Ok(FILE_SCRIPT.replace("{OPS}", &data))
}

fn what(op: &FileOp) -> String {
    let name = |p: &str| std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string());
    match op {
        FileOp::NewFolder { path } | FileOp::NewFile { path } => format!("Couldn't create {}", name(path)),
        FileOp::Rename { path, .. } => format!("Couldn't rename {}", name(path)),
        FileOp::Delete { path } => format!("Couldn't delete {}", name(path)),
        FileOp::Copy { from, .. } => format!("Couldn't copy {}", name(from)),
        FileOp::Move { from, .. } => format!("Couldn't move {}", name(from)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_names_the_way_people_type_them() {
        let s = |x: &str| split_user(x).unwrap();
        assert_eq!(s(r"MITHJEM\admin"), ("admin".into(), Some("MITHJEM".into())));
        assert_eq!(s("admin@mithjem"), ("admin".into(), Some("mithjem".into())));
        assert_eq!(s("admin@mithjem.dk"), ("admin@mithjem.dk".into(), None));
        assert_eq!(s(r".\admin"), ("admin".into(), Some(".".into())));
        assert_eq!(s(" admin "), ("admin".into(), Some(".".into())));
        for bad in ["", r"a\", "@x", "a@", r"a\b\c"] {
            assert!(split_user(bad).unwrap_err().starts_with("SIGNIN:"), "{bad}");
        }
    }

    #[test]
    fn the_window_says_how_to_sign_in() {
        let a: Auth = serde_json::from_str(r#"{"kind":"other","user":"PC\\admin","password":"x"}"#).unwrap();
        assert!(matches!(a, Auth::Other { ref user, .. } if user == r"PC\admin"));
        assert!(matches!(serde_json::from_str::<Auth>(r#"{"kind":"me"}"#).unwrap(), Auth::Me));
        assert!(matches!(serde_json::from_str::<Auth>(r#"{"kind":"saved","id":"7"}"#).unwrap(), Auth::Saved { ref id } if id == "7"));
    }

    #[test]
    fn file_changes_stay_on_this_pc() {
        for p in [r"\\server\share\x", "relative", r"\\?\C:\x"] {
            assert!(file_script(&[FileOp::Delete { path: p.into() }]).is_err(), "{p}");
        }
        assert!(file_script(&[FileOp::Rename { path: r"C:\x".into(), to: r"a\b".into() }]).is_err());
    }

    /// Runs the real script (without administrator rights) on names that would run as commands if they were ever
    /// put into the script as text.
    #[cfg(windows)]
    #[test]
    fn names_are_never_run_as_commands() {
        let d = std::env::temp_dir().join(format!("files-admin-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("dir $(New-Item pwned1) [x]")).unwrap();
        std::fs::write(d.join("dir $(New-Item pwned1) [x]").join("in.txt"), "in").unwrap();
        let bad = ["a$(New-Item -Path pwned2).txt", "it’s ‘q’ '; New-Item pwned3; '.txt", "b`$(x).txt"];
        for n in &bad {
            std::fs::write(d.join(n), "x").unwrap();
        }
        let p = |n: &str| d.join(n).to_string_lossy().into_owned();
        let ops = vec![
            FileOp::Copy { from: p(bad[0]), to: p("copy $(New-Item pwned4).txt") },
            FileOp::Rename { path: p(bad[1]), to: "renamed $(x).txt".into() },
            FileOp::Copy { from: p("dir $(New-Item pwned1) [x]"), to: p("dir copy") },
            FileOp::NewFolder { path: p("new [1] $(New-Item pwned5)") },
            FileOp::NewFile { path: p("new $(x).txt") },
            FileOp::Delete { path: p(bad[2]) },
        ];
        let plain = |file: &str, args: &str| -> Res<u32> {
            let s = std::process::Command::new(file).current_dir(&d).args(args.split(' ')).status().map_err(|e| e.to_string())?;
            Ok(s.code().unwrap_or(1) as u32)
        };
        through_pipe(&file_script(&ops).unwrap(), plain).unwrap();
        let names: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(!names.iter().any(|n| n.starts_with("pwned")), "{names:?}");
        for n in ["copy $(New-Item pwned4).txt", "renamed $(x).txt", "new [1] $(New-Item pwned5)", "new $(x).txt", bad[0]] {
            assert!(d.join(n).exists(), "{n}: {names:?}");
        }
        assert_eq!(std::fs::read_to_string(d.join("dir copy").join("in.txt")).unwrap(), "in");
        assert!(!d.join(bad[1]).exists() && !d.join(bad[2]).exists());
        // Nothing that is there gets replaced.
        let again = through_pipe(&file_script(&[FileOp::Copy { from: p(bad[0]), to: p("renamed $(x).txt") }]).unwrap(), plain).unwrap_err();
        assert!(again.starts_with("Couldn't copy a$(New-Item -Path pwned2).txt: Something with that name is already there"), "{again}");
        assert_eq!(std::fs::read_to_string(d.join("renamed $(x).txt")).unwrap(), "x");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The same way the elevated PowerShell does it, only without administrator rights (no Windows prompt).
    #[cfg(windows)]
    #[test]
    fn script_and_answer_go_through_the_pipe() {
        let plain = |file: &str, args: &str| -> Res<u32> {
            let s = std::process::Command::new(file).args(args.split(' ')).status().map_err(|e| e.to_string())?;
            Ok(s.code().unwrap_or(1) as u32)
        };
        assert_eq!(through_pipe("'æøå ' + (2 + 3)", plain).unwrap().trim(), "æøå 5");
        assert_eq!(through_pipe("throw 'Nope, Windows said no'", plain).unwrap_err(), "Nope, Windows said no");
        // Never connects (as when you say No): no answer, and no hang.
        assert!(through_pipe("1", |_, _| Ok(0)).is_err());
    }

    /// Made-up account, so no real one can get locked out: `cargo test -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn a_wrong_account_says_so() {
        let a = Auth::Other { user: r".\files-test-nobody".into(), password: "not-a-password".into() };
        let e = run(&a, Job::Script("1")).unwrap_err();
        assert_eq!(e, "SIGNIN: The user name or password is wrong.");
    }

    #[test]
    fn the_script_is_checked_before_it_runs() {
        let b = boot_script("files-admin-1-ab", "ABC");
        assert!(b.contains("'files-admin-1-ab'") && b.contains("-ne 'ABC'") && b.contains("exit 87"));
        // The command line Windows passes on stays far below its 32,767 characters.
        assert!(crate::tools::robojobs::encode_command(&b).len() < 4000);
        assert!(RELAY.len() < 1000);
    }
}
