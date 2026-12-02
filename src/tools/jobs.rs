//! Long-running tool jobs: a cancel flag per job id and throttled progress events to the window.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default, Clone)]
pub struct Jobs(Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>);

impl Jobs {
    /// Registers job `id` (chosen by the window) and returns its cancel flag.
    pub fn start(&self, id: u64) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(id, flag.clone());
        flag
    }
    pub fn cancel(&self, id: u64) {
        if let Some(f) = self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&id) {
            f.store(true, Ordering::Relaxed);
        }
    }
    pub fn finish(&self, id: u64) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub job: u64,
    pub done: u64,
    pub total: u64,
    pub label: String,
}

/// Sends `tool-progress` events, at most about ten per second (plus the final one).
pub struct Reporter {
    app: Option<tauri::AppHandle>,
    job: u64,
    last: Instant,
}

impl Reporter {
    pub fn new(app: Option<tauri::AppHandle>, job: u64) -> Reporter {
        Reporter { app, job, last: Instant::now() - Duration::from_secs(1) }
    }
    pub fn report(&mut self, done: u64, total: u64, label: &str) {
        if self.last.elapsed() < Duration::from_millis(100) && done < total {
            return;
        }
        self.last = Instant::now();
        if let Some(app) = &self.app {
            use tauri::Emitter;
            let _ = app.emit("tool-progress", Progress { job: self.job, done, total, label: label.to_string() });
        }
    }
}

pub fn cancelled(flag: &AtomicBool) -> bool {
    flag.load(Ordering::Relaxed)
}
