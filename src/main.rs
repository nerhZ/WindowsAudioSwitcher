// Prevents an empty console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use windows_audio_switcher::log::log_line;

/// Only one instance may run at a time. A named kernel mutex is the guard:
/// creating it when another instance already holds it reports
/// `ERROR_ALREADY_EXISTS`, and the second process exits immediately. The
/// handle is intentionally left open for the lifetime of the process.
#[cfg(target_os = "windows")]
fn ensure_single_instance() {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    match unsafe { CreateMutexW(None, false, w!("Local\\com.audioswitch.app.single-instance")) } {
        Ok(_mutex) => {
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                std::process::exit(0);
            }
        }
        Err(_) => {
            log_line("single-instance guard unavailable; continuing");
        }
    }
}

/// Ensure Normal process priority (Windows Task Scheduler defaults tasks to
/// Below Normal unless configured, so this is a belt-and-suspenders guard).
#[cfg(target_os = "windows")]
fn ensure_normal_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, SetPriorityClass, NORMAL_PRIORITY_CLASS,
    };
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
    }
}

#[cfg(not(target_os = "windows"))]
fn ensure_single_instance() {}

#[cfg(not(target_os = "windows"))]
fn ensure_normal_priority() {}

fn main() {
    ensure_single_instance();
    ensure_normal_priority();

    if let Err(err) = windows_audio_switcher::tray::run() {
        log_line(&format!("fatal: {err}"));
        std::process::exit(1);
    }
}
