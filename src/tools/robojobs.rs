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
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Files")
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
        Err(_) => 16,
    }
}

// In Task Scheduler's root folder: normal users may not create folders there.
fn task_leaf(id: &str) -> String {
    format!("Files Robocopy {id}")
}
fn task_name(id: &str) -> String {
    task_leaf(id)
}

/// One argument quoted the way Windows programs split their command line.
fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_like_windows() {
        assert_eq!(super::quote_arg("/SC"), "/SC");
        assert_eq!(super::quote_arg("a b"), "\"a b\"");
        assert_eq!(super::quote_arg(r#""C:\x y\f.exe" --robocopy-job 1"#), r#""\"C:\x y\f.exe\" --robocopy-job 1""#);
        assert_eq!(super::quote_arg(r"C:\a b\"), r#""C:\a b\\""#);
    }
}

#[cfg(windows)]
fn schtasks(args: &[String]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("schtasks.exe").args(args).creation_flags(CREATE_NO_WINDOW).output().map_err(|e| format!("Couldn't start Task Scheduler: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    // Some PCs only let administrators create tasks. Then ask Windows (UAC) and run it elevated once;
    // the task itself still runs as you, without administrator rights.
    if denied(&out.stderr) {
        let line = args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ");
        let script = "try { $p = Start-Process schtasks.exe -ArgumentList $env:FILES_ARG_LINE -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ErrorAction Stop; $p.ExitCode } catch { 'cancelled' }";
        return match super::powershell(script, &[("FILES_ARG_LINE", &line)])?.trim() {
            "0" => Ok(()),
            "cancelled" => Err("Windows needs administrator permission to change schedules on this PC, and it wasn't given.".into()),
            _ => Err("Task Scheduler refused the change, even as administrator.".into()),
        };
    }
    let msg = robocopy::decode(&out.stderr);
    let msg = msg.trim().trim_start_matches("ERROR:").trim_start_matches("FEJL:").trim();
    Err(if msg.is_empty() { "Task Scheduler refused the schedule.".into() } else { msg.to_string() })
}
/// "Access is denied" in a few Windows languages (schtasks gives no other hint).
#[cfg(windows)]
fn denied(stderr: &[u8]) -> bool {
    let m = robocopy::decode(stderr).to_lowercase();
    ["access", "adgang", "zugriff", "accès", "acceso", "0x80070005"].iter().any(|w| m.contains(w))
}

#[cfg(not(windows))]
fn schtasks(_: &[String]) -> Result<(), String> {
    Err("Schedules need Windows.".into())
}

fn unschedule(id: &str) -> Result<(), String> {
    match schtasks(&["/Delete".into(), "/F".into(), "/TN".into(), task_name(id)]) {
        // Already gone (deleted in Task Scheduler) is fine.
        Err(e) if !task_exists(id) => {
            let _ = e;
            Ok(())
        }
        r => r,
    }
}

fn task_exists(id: &str) -> bool {
    next_runs().iter().any(|(n, _)| *n == task_leaf(id))
}

/// Sets or removes the job's schedule in Windows Task Scheduler.
pub fn set_schedule(id: &str, schedule: Option<Schedule>) -> Result<SavedJob, String> {
    let mut jobs = load();
    let job = jobs.iter_mut().find(|j| j.id == id).ok_or("That job was deleted.")?;
    match &schedule {
        None => unschedule(id)?,
        Some(s) => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let tr = format!("\"{}\" --robocopy-job {id}", exe.display());
            let mut a: Vec<String> = vec!["/Create".into(), "/F".into(), "/TN".into(), task_name(id), "/TR".into(), tr];
            let time_ok = |t: &str| t.len() == 5 && t.as_bytes()[2] == b':' && t[..2].parse::<u8>().is_ok_and(|h| h < 24) && t[3..].parse::<u8>().is_ok_and(|m| m < 60);
            match s.kind.as_str() {
                "daily" | "weekly" => {
                    if !time_ok(&s.time) {
                        return Err("Choose a time like 08:00.".into());
                    }
                    a.extend(["/SC".into(), s.kind.to_uppercase(), "/ST".into(), s.time.clone()]);
                    if s.kind == "weekly" {
                        if !["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"].contains(&s.day.as_str()) {
                            return Err("Choose a weekday.".into());
                        }
                        a.extend(["/D".into(), s.day.clone()]);
                    }
                }
                "logon" => a.extend(["/SC".into(), "ONLOGON".into()]),
                _ => return Err("Choose daily, weekly or at logon.".into()),
            }
            schtasks(&a)?;
        }
    }
    job.schedule = schedule;
    let out = job.clone();
    store(&jobs)?;
    Ok(out)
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
