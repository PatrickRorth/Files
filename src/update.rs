//! Updates. Files asks GitHub for a newer version (once a day, or when asked in Settings › About), downloads the
//! installer, checks its signature against the key in tauri.conf.json and runs it. Without internet, the installer
//! itself is the update: double-clicked, or run without questions (`Files_x64_EN_<version>.exe /S`, as SCCM does).

use serde::Serialize;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::UpdaterExt;

/// The update found by the last check, ready to install.
#[derive(Default)]
pub struct Pending(Mutex<Option<tauri_plugin_updater::Update>>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    version: String,
    notes: String,
}

#[derive(Serialize, Clone)]
struct Progress {
    done: u64,
    total: u64,
}

/// A newer version on GitHub, or None when this one is the newest.
#[tauri::command]
pub async fn update_check(app: AppHandle, pending: State<'_, Pending>) -> Result<Option<Found>, String> {
    allowed()?;
    let found = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    let out = found.as_ref().map(|f| Found { version: f.version.clone(), notes: f.body.clone().unwrap_or_default() });
    *pending.0.lock().unwrap() = found;
    Ok(out)
}

/// Downloads the update found by `update_check`, checks its signature and runs the installer, which closes Files and
/// starts it again when it is done. Progress goes out as `update-progress` events.
#[tauri::command]
pub async fn update_install(app: AppHandle, pending: State<'_, Pending>) -> Result<(), String> {
    allowed()?;
    let Some(update) = pending.0.lock().unwrap().take() else { return Err("Check for updates first.".into()) };
    let mut done = 0u64;
    update
        .download_and_install(
            |n, total| {
                done += n as u64;
                let _ = app.emit("update-progress", Progress { done, total: total.unwrap_or(0) });
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())
}

fn allowed() -> Result<(), String> {
    if !crate::install::get().updates {
        return Err("Updates are turned off for this PC (Updates=0 when Files was installed).".into());
    }
    if crate::install::admin_updates() {
        return Err("Files is installed for everyone on this PC, so your administrator installs its updates.".into());
    }
    Ok(())
}

/// What Settings › About shows: where settings are kept, and whether Files may look for updates here.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    settings: String,
    chosen: bool,
    updates: bool,
    admin_updates: bool,
}

#[tauri::command]
pub fn install_info() -> Info {
    let i = crate::install::get();
    Info {
        settings: crate::install::data_dir().to_string_lossy().into_owned(),
        chosen: i.settings.is_some(),
        updates: i.updates,
        admin_updates: crate::install::admin_updates(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_app_knows_where_to_look_and_which_key_to_trust() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let u = &conf["plugins"]["updater"];
        assert!(u["pubkey"].as_str().is_some_and(|k| k.len() > 100), "a public key");
        assert!(u["endpoints"][0].as_str().unwrap().starts_with("https://github.com/"));
        assert_eq!(conf["bundle"]["createUpdaterArtifacts"], true, "installers get a signature");
    }
}
