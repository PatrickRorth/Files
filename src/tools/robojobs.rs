//! Saved Robocopy jobs: a name plus all Robocopy options, kept in %LOCALAPPDATA%\Files\robocopy-jobs.json.
//! A job runs from the list in Files, or on a schedule through Windows Task Scheduler, which starts
//! `files.exe --robocopy-job <id>` without a window. Every run writes a log and its result back to the file.

use super::jobs::Reporter;
use super::robocopy::{self, Options};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Schedule {
    /// "daily", "weekly" or "logon".
    pub kind: String,
    /// "HH:MM" (daily and weekly).
    pub time: String,
    /// "MON".."SUN" (weekly).
    pub day: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct LastRun {
    /// Milliseconds since 1970.
    pub at: i64,
    pub files: u64,
    pub bytes: u64,
    pub error_count: u64,
    pub exit_code: i32,
    pub cancelled: bool,
    /// "list" or "schedule".
    pub how: String,
    pub log: String,
    /// When the run couldn't start at all (missing folder and the like).
    pub error: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedJob {
    pub id: String,
    pub name: String,
    pub options: Options,
    pub schedule: Option<Schedule>,
    pub last: Option<LastRun>,
    /// Filled in by `list` from Task Scheduler: the next run, as an ISO time.
    #[serde(skip_deserializing)]
    pub next_run: String,
}

fn dir() -> PathBuf {
    // Asks Windows for the folder: Task Scheduler may start us without %LOCALAPPDATA% set.
    dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("Files")
}
fn file() -> PathBuf {
    dir().join("robocopy-jobs.json")
}
/// Where a job's runs are logged when the job has no log file of its own.
pub fn log_path(id: &str) -> PathBuf {
    dir().join("robocopy-logs").join(format!("{id}.txt"))
}

pub fn load() -> Vec<SavedJob> {
    std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
fn store(jobs: &[SavedJob]) -> Result<(), String> {
    std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    let tmp = file().with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(jobs).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, file()).map_err(|e| format!("Couldn't save the Robocopy jobs: {e}"))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Saves a new job (empty id) or replaces the one with the same id. Returns the saved job.
pub fn save(mut job: SavedJob) -> Result<SavedJob, String> {
    if job.name.trim().is_empty() {
        return Err("Give the job a name.".into());
    }
    robocopy::plan(&job.options)?;
    let mut jobs = load();
    if job.id.is_empty() {
        job.id = format!("{:x}", now_ms());
        jobs.push(job.clone());
    } else if let Some(j) = jobs.iter_mut().find(|j| j.id == job.id) {
        // The schedule and last result belong to the job, not to the editor.
        job.schedule = j.schedule.clone();
        job.last = j.last.clone();
        *j = job.clone();
    } else {
        return Err("That job was deleted.".into());
    }
    store(&jobs)?;
    Ok(job)
}

pub fn delete(id: &str) -> Result<(), String> {
    let mut jobs = load();
    if let Some(j) = jobs.iter().find(|j| j.id == id) {
        if j.schedule.is_some() {
            unschedule(id)?;
        }
    }
    jobs.retain(|j| j.id != id);
    let _ = std::fs::remove_file(log_path(id));
    store(&jobs)
}

/// All jobs, with the next scheduled run from Task Scheduler.
pub fn list() -> Vec<SavedJob> {
    let mut jobs = load();
    if jobs.iter().any(|j| j.schedule.is_some()) {
        let next = next_runs();
        for j in &mut jobs {
            if let Some((_, t)) = next.iter().find(|(n, _)| *n == task_leaf(&j.id)) {
                j.next_run = t.clone();
            }
        }
    }
    jobs
}

/// Runs job `id` and records the result. `how` is "list" or "schedule".
pub fn run(id: &str, how: &str, flag: &AtomicBool, rep: &mut Reporter) -> Result<robocopy::Summary, String> {
    let job = load().into_iter().find(|j| j.id == id).ok_or("That job was deleted.")?;
    let mut o = job.options.clone();
    if o.log.trim().is_empty() {
        let p = log_path(id);
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        o.log = p.to_string_lossy().into_owned();
    }
    let started = now_ms();
    let r = robocopy::run(&o, flag, rep);
    let last = match &r {
        Ok(s) => LastRun { at: started, files: s.files, bytes: s.bytes, error_count: s.error_count, exit_code: s.exit_code, cancelled: s.cancelled, how: how.into(), log: o.log.clone(), error: String::new() },
        Err(e) => LastRun { at: started, how: how.into(), log: o.log.clone(), error: e.clone(), exit_code: 16, ..Default::default() },
    };
    // Read again: the window may have changed other jobs while this one ran.
    let mut jobs = load();
    if let Some(j) = jobs.iter_mut().find(|j| j.id == id) {
        j.last = Some(last);
        store(&jobs)?;
    }
    r
}

/// `files.exe --robocopy-job <id>`: the scheduled run. Returns Robocopy's exit code (8 or more = failed).
pub fn run_headless(id: &str) -> i32 {
    let flag = AtomicBool::new(false);
    match run(id, "schedule", &flag, &mut Reporter::new(None, 0)) {
        Ok(s) => s.exit_code,
        Err(e) => {
            // Nobody sees a scheduled run, so leave the reason in its log.
            use std::io::Write;
            let p = log_path(id);
            let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
            // The log is UTF-16 (see robocopy::run), so write the same.
            let new = std::fs::metadata(&p).map(|m| m.len() == 0).unwrap_or(true);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
                let text = format!("{}Files couldn't run this job: {e}\r\n", if new { "\u{feff}" } else { "\r\n" });
                let _ = f.write_all(&text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
            }
            16
        }
    }
}

// In Task Scheduler's root folder: normal users may not create folders there.
fn task_leaf(id: &str) -> String {
    format!("Files Robocopy {id}")
}
fn task_name(id: &str) -> String {
    task_leaf(id)
}

/// A PowerShell string literal.
fn ps_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Base64 of the script as UTF-16, for `powershell -EncodedCommand` (no quoting, no environment needed).
pub(crate) fn encode_command(script: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// The PowerShell that creates (or with `None` removes) the job's task. The task runs as the signed-in
/// user, only while signed in: that needs no password and keeps access to network shares.
fn task_script(id: &str, schedule: Option<&Schedule>) -> Result<String, String> {
    let name = ps_str(&task_name(id));
    let Some(s) = schedule else {
        return Ok(format!("if (Get-ScheduledTask -TaskName {name} -ErrorAction SilentlyContinue) {{ Unregister-ScheduledTask -TaskName {name} -Confirm:$false }}"));
    };
    let user = ps_str(&format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default()));
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let time_ok = |t: &str| t.len() == 5 && t.as_bytes()[2] == b':' && t[..2].parse::<u8>().is_ok_and(|h| h < 24) && t[3..].parse::<u8>().is_ok_and(|m| m < 60);
    let days = [("MON", "Monday"), ("TUE", "Tuesday"), ("WED", "Wednesday"), ("THU", "Thursday"), ("FRI", "Friday"), ("SAT", "Saturday"), ("SUN", "Sunday")];
    let trigger = match s.kind.as_str() {
        "daily" | "weekly" if !time_ok(&s.time) => return Err("Choose a time like 08:00.".into()),
        "daily" => format!("New-ScheduledTaskTrigger -Daily -At {}", ps_str(&s.time)),
        "weekly" => {
            let day = days.iter().find(|d| d.0 == s.day).ok_or("Choose a weekday.")?.1;
            format!("New-ScheduledTaskTrigger -Weekly -DaysOfWeek {day} -At {}", ps_str(&s.time))
        }
        "logon" => format!("New-ScheduledTaskTrigger -AtLogOn -User {user}"),
        _ => return Err("Choose daily, weekly or at sign-in.".into()),
    };
    Ok(format!(
        "$a = New-ScheduledTaskAction -Execute {} -Argument {}\n\
         $t = {trigger}\n\
         $p = New-ScheduledTaskPrincipal -UserId {user} -LogonType Interactive -RunLevel Limited\n\
         $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero)\n\
         Register-ScheduledTask -TaskName {name} -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null",
        ps_str(&exe.to_string_lossy()),
        ps_str(&format!("--robocopy-job {id}")),
    ))
}

/// Runs a Task Scheduler script. Some PCs only let administrators create tasks: then Windows asks (UAC)
/// and the script runs elevated once. The task itself still runs as you, without administrator rights.
#[cfg(windows)]
fn run_task_script(body: &str) -> Result<(), String> {
    let err = match super::powershell(&format!("$ErrorActionPreference = 'Stop'\n{body}"), &[]) {
        Ok(_) => return Ok(()),
        Err(e) => e,
    };
    let l = err.to_lowercase();
    if !["access", "adgang", "zugriff", "accès", "acceso", "0x80070005"].iter().any(|w| l.contains(w)) {
        return Err(err);
    }
    let enc = encode_command(&format!("try {{ $ErrorActionPreference = 'Stop'\n{body}\nexit 0 }} catch {{ exit 1 }}"));
    let outer = "try { $p = Start-Process powershell.exe -ArgumentList '-NoProfile','-NonInteractive','-WindowStyle','Hidden','-EncodedCommand',$env:FILES_ARG_ENC -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ErrorAction Stop; $p.ExitCode } catch { 'cancelled' }";
    match super::powershell(outer, &[("FILES_ARG_ENC", &enc)])?.trim() {
        "0" => Ok(()),
        "cancelled" => Err("Windows needs administrator permission to change schedules on this PC, and it wasn't given.".into()),
        _ => Err("Task Scheduler refused the change, even as administrator.".into()),
    }
}
#[cfg(not(windows))]
fn run_task_script(_: &str) -> Result<(), String> {
    Err("Schedules need Windows.".into())
}

fn unschedule(id: &str) -> Result<(), String> {
    run_task_script(&task_script(id, None)?)
}

/// Sets or removes the job's schedule in Windows Task Scheduler.
pub fn set_schedule(id: &str, schedule: Option<Schedule>) -> Result<SavedJob, String> {
    let mut jobs = load();
    let job = jobs.iter_mut().find(|j| j.id == id).ok_or("That job was deleted.")?;
    run_task_script(&task_script(id, schedule.as_ref())?)?;
    job.schedule = schedule;
    let out = job.clone();
    store(&jobs)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn encodes_for_powershell() {
        // [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('exit 0'))
        assert_eq!(super::encode_command("exit 0"), "ZQB4AGkAdAAgADAA");
        assert_eq!(super::encode_command("a"), "YQA=");
        assert_eq!(super::ps_str("it's"), "'it''s'");
    }
}

/// (task name, next run as ISO time) for the tasks in Task Scheduler's Files folder.
fn next_runs() -> Vec<(String, String)> {
    #[cfg(windows)]
    {
        let script = "Get-ScheduledTask -TaskName 'Files Robocopy *' -ErrorAction SilentlyContinue | ForEach-Object { $i = $_ | Get-ScheduledTaskInfo; $n = ''; if ($i.NextRunTime) { $n = $i.NextRunTime.ToString('o') }; \"$($_.TaskName)`t$n\" }";
        super::powershell(script, &[])
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t').map(|(a, b)| (a.trim().to_string(), b.trim().to_string())))
            .collect()
    }
    #[cfg(not(windows))]
    Vec::new()
}
