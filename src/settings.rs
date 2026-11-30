//! Persisted user preferences (`%LOCALAPPDATA%\com.audioswitch.app\settings.txt`).
//!
//! Cached in memory so opening the tray menu never touches disk.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::log::{app_data_dir, log_line};

static UPDATE_CHECK: OnceLock<AtomicBool> = OnceLock::new();

fn settings_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("settings.txt"))
}

fn load_update_check() -> bool {
    let Some(path) = settings_path() else {
        return true;
    };
    std::fs::read_to_string(path)
        .map(|s| s.trim() == "true")
        .unwrap_or(true)
}

/// Whether to check for updates on startup (defaults to `true`).
pub fn update_check_enabled() -> bool {
    UPDATE_CHECK
        .get_or_init(|| AtomicBool::new(load_update_check()))
        .load(Ordering::Relaxed)
}

/// Persist and cache the update-check preference.
pub fn set_update_check_enabled(enabled: bool) {
    UPDATE_CHECK
        .get_or_init(|| AtomicBool::new(enabled))
        .store(enabled, Ordering::Relaxed);

    let Some(path) = settings_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(err) = std::fs::write(&path, if enabled { "true" } else { "false" }) {
        log_line(&format!("settings: write failed: {err}"));
    }
}
