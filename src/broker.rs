//! One hidden helper process per saved identity: `files.exe --broker <id>`.
//!
//! The helper reads the identity's password from Windows Credential Manager itself, signs in
//! network-only and then runs file operations sent by the window as JSON lines over its private
//! stdin/stdout. A separate process keeps each identity's network sessions apart (Windows allows
//! only one set of credentials per server per logon session) and keeps the password out of the
//! window process.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

type Res<T> = Result<T, String>;

#[derive(Serialize, Deserialize)]
pub(crate) struct Request {
    pub op: String,
    pub args: Value,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Reply {
    pub ok: bool,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub error: String,
}

/* ---------- helper process side ---------- */

pub fn serve(id: &str) -> i32 {
    // Sign in once; if that fails, every request answers with the reason.
    let ready: Res<()> = (|| {
        let ident = crate::identity::find(id).ok_or("This identity no longer exists.")?;
        let (user, mut password) = crate::identity::vault::read(&crate::identity::target(id))?;
        let user = if user.is_empty() { ident.qualified() } else { user };
        let r = crate::identity::impersonate_network_only(&user, &password);
        password.clear();
        r
    })();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let reply = match (&ready, serde_json::from_str::<Request>(&line)) {
            (Err(e), _) => Reply { ok: false, value: Value::Null, error: e.clone() },
            (_, Err(e)) => Reply { ok: false, value: Value::Null, error: format!("Bad request: {e}") },
            (Ok(()), Ok(req)) => match crate::exec_op(&req.op, &req.args) {
                Ok(value) => Reply { ok: true, value, error: String::new() },
                Err(error) => Reply { ok: false, value: Value::Null, error },
            },
        };
        let text = serde_json::to_string(&reply).unwrap_or_else(|_| r#"{"ok":false,"error":"Couldn't send the answer."}"#.into());
        if writeln!(out, "{text}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
    0
}

/* ---------- window side ---------- */

struct Proc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Default)]
pub struct Brokers(Arc<Mutex<HashMap<String, Arc<Mutex<Option<Proc>>>>>>);

impl Brokers {
    fn slot(&self, id: &str) -> Arc<Mutex<Option<Proc>>> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(id.to_string()).or_default().clone()
    }

    /// Stops the helper for `id` (after the identity was edited or removed).
    pub fn stop(&self, id: &str) {
        let slot = self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        if let Some(slot) = slot {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    /// Runs `op` as identity `id`. Blocking; call it from a worker thread.
    pub fn call(&self, id: &str, op: &str, args: Value) -> Res<Value> {
        if crate::identity::find(id).is_none() {
            return Err("This tab uses an identity that no longer exists. Pick another one.".into());
        }
        let slot = self.slot(id);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let line = serde_json::to_string(&Request { op: op.into(), args }).map_err(|e| e.to_string())?;
        // One retry with a fresh helper, in case the old one was closed or crashed.
        for attempt in 0..2 {
            if guard.is_none() {
                *guard = Some(spawn(id)?);
            }
            let p = guard.as_mut().unwrap();
            let mut answer = String::new();
            let io = writeln!(p.stdin, "{line}")
                .and_then(|_| p.stdin.flush())
                .and_then(|_| p.stdout.read_line(&mut answer));
            match io {
                Ok(n) if n > 0 => {
                    let r: Reply = serde_json::from_str(&answer).map_err(|e| format!("The identity helper sent a bad answer: {e}"))?;
                    return if r.ok { Ok(r.value) } else { Err(r.error) };
                }
                _ => {
                    *guard = None;
                    if attempt == 1 {
                        return Err("The helper for this identity stopped. Try again.".into());
                    }
                }
            }
        }
        unreachable!()
    }
}

fn spawn(id: &str) -> Res<Proc> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.args(["--broker", id]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start the helper for this identity: {e}"))?;
    let stdin = child.stdin.take().ok_or("Couldn't talk to the identity helper.")?;
    let stdout = BufReader::new(child.stdout.take().ok_or("Couldn't talk to the identity helper.")?);
    Ok(Proc { child, stdin, stdout })
}
