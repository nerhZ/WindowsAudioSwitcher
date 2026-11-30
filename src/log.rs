//! Thread-safe rotating file logger.
//!
//! Release builds use the Windows GUI subsystem (no console), so `%LOCALAPPDATA%\com.audioswitch.app\app.log`
//! is the primary way to observe updater, autostart, and audio errors.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// Maximum `app.log` size before rotating to `app.log.old`.
const LOG_MAX_BYTES: u64 = 256 * 1024;

static DATA_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());

/// App data directory: `%LOCALAPPDATA%\com.audioswitch.app`.
pub fn app_data_dir() -> Option<&'static PathBuf> {
    DATA_DIR
        .get_or_init(|| {
            let local = std::env::var("LOCALAPPDATA").ok()?;
            let dir = PathBuf::from(local).join("com.audioswitch.app");
            let _ = std::fs::create_dir_all(&dir);
            Some(dir)
        })
        .as_ref()
}

/// Append a timestamped line to `app.log`, rotating at [`LOG_MAX_BYTES`].
pub fn log_line(message: &str) {
    let Some(dir) = app_data_dir() else {
        return;
    };
    let _guard = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let file = dir.join("app.log");

    if std::fs::metadata(&file)
        .map(|m| m.len() > LOG_MAX_BYTES)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(&file, dir.join("app.log.old"));
    }

    let opened = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .or_else(|_| {
            let _ = std::fs::create_dir_all(dir);
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&file)
        });

    if let Ok(mut f) = opened {
        let _ = writeln!(f, "{} {message}", local_timestamp());
    }
}

/// Best-effort local timestamp via `GetLocalTime` (no extra crate deps).
fn local_timestamp() -> String {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::SYSTEMTIME;
        use windows::Win32::System::SystemInformation::GetLocalTime;
        let st: SYSTEMTIME = unsafe { GetLocalTime() };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        "????-??-?? ??:??:??".to_string()
    }
}
