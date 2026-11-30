//! Background & on-demand auto-updater using native Windows WinHTTP + minisign
//! verification.
//!
//! Fetches the same `latest.json` manifest and base64-wrapped minisign `.sig`
//! format used since v1.0.0 so existing installations upgrade seamlessly.

#[cfg(target_os = "windows")]
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use semver::Version;
#[cfg(target_os = "windows")]
use serde::Deserialize;

use crate::log::log_line;
use crate::settings::update_check_enabled;

#[cfg(target_os = "windows")]
const MANIFEST_URL: &str =
    "https://github.com/nerhZ/WindowsAudioSwitcher/releases/latest/download/latest.json";

/// Base64-encoded minisign public key matching the release signing keypair.
pub const UPDATER_PUBKEY_B64: &str =
    "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEU3NkMzNkRBMERBMjBGMTkKUldRWkQ2SU4yalpzNXhHRXVjVG9od2tSZ1FkMmZweVYrVjBjY2FxaG80L0FqNEJlandra05SUisK";

#[cfg(target_os = "windows")]
const PLATFORM_KEY: &str = "windows-x86_64";
const TEMP_INSTALLER_PREFIX: &str = "Windows-Audio-Switcher-";
const TEMP_INSTALLER_SUFFIX: &str = "-setup.exe";
#[cfg(target_os = "windows")]
const MAX_MANIFEST_BYTES: usize = 512 * 1024;
#[cfg(target_os = "windows")]
const MAX_INSTALLER_BYTES: usize = 64 * 1024 * 1024;
#[cfg(target_os = "windows")]
const STARTUP_DELAY: std::time::Duration = std::time::Duration::from_secs(15);
#[cfg(target_os = "windows")]
const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

static CHECK_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "windows")]
#[derive(Debug, Deserialize)]
struct LatestManifest {
    version: String,
    platforms: HashMap<String, PlatformAsset>,
}

#[cfg(target_os = "windows")]
#[derive(Debug, Deserialize)]
struct PlatformAsset {
    url: String,
    signature: String,
}

/// Outcome of a user-triggered "Check for updates now" action.
#[derive(Debug, Clone)]
pub enum ManualCheckResult {
    UpToDate(String),
    Installing(String),
    SkippedLocalBuild,
    AlreadyChecking,
    Failed(String),
}

/// Remove any leftover `Windows-Audio-Switcher-*-setup.exe` installers from
/// `%TEMP%` left behind by previous auto-updates.
pub fn cleanup_temp_installers() {
    let temp = std::env::temp_dir();
    let Ok(entries) = std::fs::read_dir(&temp) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(TEMP_INSTALLER_PREFIX)
            && name_str.ends_with(TEMP_INSTALLER_SUFFIX)
            && std::fs::remove_file(entry.path()).is_ok()
        {
            log_line(&format!("update: cleaned up stale temp installer {name_str}"));
        }
    }
}

/// Verify `data` against a base64-encoded minisign signature and public key.
pub fn verify_signature(data: &[u8], b64_signature: &str, b64_pubkey: &str) -> Result<(), String> {
    let engine = base64::engine::general_purpose::STANDARD;

    let pk_bytes = engine
        .decode(b64_pubkey.trim())
        .map_err(|err| format!("invalid base64 pubkey: {err}"))?;
    let pk_str = String::from_utf8(pk_bytes).map_err(|err| format!("invalid UTF-8 pubkey: {err}"))?;
    let public_key =
        PublicKey::decode(&pk_str).map_err(|err| format!("invalid minisign pubkey: {err}"))?;

    let sig_bytes = engine
        .decode(b64_signature.trim())
        .map_err(|err| format!("invalid base64 signature: {err}"))?;
    let sig_str =
        String::from_utf8(sig_bytes).map_err(|err| format!("invalid UTF-8 signature: {err}"))?;
    let signature =
        Signature::decode(&sig_str).map_err(|err| format!("invalid minisign signature: {err}"))?;

    public_key
        .verify(data, &signature, false)
        .map_err(|err| format!("signature verification failed: {err}"))
}

/// Check whether `remote_version` is strictly newer than `current_version`.
pub fn is_newer_version(current_version: &str, remote_version: &str) -> Result<bool, String> {
    let current = Version::parse(current_version.trim_start_matches('v'))
        .map_err(|err| format!("invalid current version '{current_version}': {err}"))?;
    let remote = Version::parse(remote_version.trim_start_matches('v'))
        .map_err(|err| format!("invalid remote version '{remote_version}': {err}"))?;
    Ok(remote > current)
}

/// True when running straight out of a local Cargo `target/` directory so a
/// local build (which pins `version = "1.0.0"`) won't overwrite itself with an
/// older published release.
pub fn is_local_cargo_build() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let lower = exe.to_string_lossy().to_ascii_lowercase();
    lower.contains("\\target\\debug\\") || lower.contains("\\target\\release\\")
}

/// Spawn a one-shot background thread to check for updates after a short boot
/// delay (so logon isn't slowed and Wi-Fi has time to connect). When an update
/// is verified and launched, invokes `request_exit` so the tray app exits
/// cleanly while the silent NSIS installer replaces and relaunches it.
pub fn spawn_update_check(request_exit: impl FnOnce() + Send + 'static) {
    if cfg!(debug_assertions) || is_local_cargo_build() {
        log_line("update: skipped (local build)");
        return;
    }
    if !update_check_enabled() {
        log_line("update: skipped (disabled in settings)");
        return;
    }

    #[cfg(target_os = "windows")]
    {
        std::thread::Builder::new()
            .name("updater".to_string())
            .spawn(move || {
                std::thread::sleep(STARTUP_DELAY);
                if !update_check_enabled() {
                    return;
                }
                if CHECK_IN_PROGRESS.swap(true, Ordering::SeqCst) {
                    return;
                }
                let _guard = ResetCheckGuard;

                log_line("update: checking for updates");
                let manifest_bytes = match windows_http::https_get(MANIFEST_URL, MAX_MANIFEST_BYTES)
                {
                    Ok(bytes) => bytes,
                    Err(first_err) => {
                        log_line(&format!(
                            "update: initial check failed ({first_err}); retrying in {}s",
                            RETRY_DELAY.as_secs()
                        ));
                        std::thread::sleep(RETRY_DELAY);
                        match windows_http::https_get(MANIFEST_URL, MAX_MANIFEST_BYTES) {
                            Ok(bytes) => bytes,
                            Err(err) => {
                                log_line(&format!("update: check failed: {err}"));
                                return;
                            }
                        }
                    }
                };

                match apply_if_newer(&manifest_bytes) {
                    Ok(Some(version)) => {
                        log_line(&format!("update: v{version} installer launched; exiting to apply"));
                        request_exit();
                    }
                    Ok(None) => log_line("update: up to date"),
                    Err(err) => log_line(&format!("update: failed: {err}")),
                }
            })
            .ok();
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = request_exit;
    }
}

/// Trigger an immediate on-demand update check from the tray menu.
pub fn spawn_manual_check(
    on_result: impl FnOnce(ManualCheckResult) + Send + 'static,
    request_exit: impl FnOnce() + Send + 'static,
) {
    if cfg!(debug_assertions) || is_local_cargo_build() {
        on_result(ManualCheckResult::SkippedLocalBuild);
        return;
    }
    if CHECK_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        on_result(ManualCheckResult::AlreadyChecking);
        return;
    }

    #[cfg(target_os = "windows")]
    {
        std::thread::Builder::new()
            .name("updater-manual".to_string())
            .spawn(move || {
                let _guard = ResetCheckGuard;
                log_line("update: manual check triggered");
                let manifest_bytes = match windows_http::https_get(MANIFEST_URL, MAX_MANIFEST_BYTES)
                {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        log_line(&format!("update: manual check failed: {err}"));
                        on_result(ManualCheckResult::Failed(err));
                        return;
                    }
                };

                match apply_if_newer(&manifest_bytes) {
                    Ok(Some(version)) => {
                        log_line(&format!(
                            "update: v{version} installer launched; exiting to apply"
                        ));
                        on_result(ManualCheckResult::Installing(version));
                        request_exit();
                    }
                    Ok(None) => {
                        log_line("update: up to date");
                        on_result(ManualCheckResult::UpToDate(
                            env!("CARGO_PKG_VERSION").to_string(),
                        ));
                    }
                    Err(err) => {
                        log_line(&format!("update: manual check failed: {err}"));
                        on_result(ManualCheckResult::Failed(err));
                    }
                }
            })
            .ok();
    }

    #[cfg(not(target_os = "windows"))]
    {
        CHECK_IN_PROGRESS.store(false, Ordering::SeqCst);
        let _ = request_exit;
        on_result(ManualCheckResult::Failed(
            "Windows Audio Switcher requires Windows".to_string(),
        ));
    }
}

#[cfg(target_os = "windows")]
struct ResetCheckGuard;

#[cfg(target_os = "windows")]
impl Drop for ResetCheckGuard {
    fn drop(&mut self) {
        CHECK_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

#[cfg(target_os = "windows")]
fn apply_if_newer(manifest_bytes: &[u8]) -> Result<Option<String>, String> {
    let manifest: LatestManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|err| format!("failed to parse latest.json: {err}"))?;

    let current = env!("CARGO_PKG_VERSION");
    if !is_newer_version(current, &manifest.version)? {
        return Ok(None);
    }

    let asset = manifest
        .platforms
        .get(PLATFORM_KEY)
        .ok_or_else(|| format!("manifest has no asset for {PLATFORM_KEY}"))?;

    log_line(&format!(
        "update: {} available (current {current}); downloading",
        manifest.version
    ));
    let installer_bytes = windows_http::https_get(&asset.url, MAX_INSTALLER_BYTES)?;
    verify_signature(&installer_bytes, &asset.signature, UPDATER_PUBKEY_B64)?;

    let temp_path = std::env::temp_dir().join(format!(
        "{TEMP_INSTALLER_PREFIX}{}{TEMP_INSTALLER_SUFFIX}",
        manifest.version
    ));
    std::fs::write(&temp_path, &installer_bytes)
        .map_err(|err| format!("failed to write installer to {}: {err}", temp_path.display()))?;

    std::process::Command::new(&temp_path)
        .arg("/S")
        .spawn()
        .map_err(|err| format!("failed to launch installer: {err}"))?;

    Ok(Some(manifest.version))
}

#[cfg(target_os = "windows")]
mod windows_http {
    use std::ffi::c_void;

    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetTimeouts, URL_COMPONENTS,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    };

    const INTERNET_SCHEME_HTTPS: WINHTTP_INTERNET_SCHEME = WINHTTP_INTERNET_SCHEME(2);

    struct HInternet(*mut c_void);

    impl Drop for HInternet {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    pub fn https_get(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
        if !url.starts_with("https://") {
            return Err("refusing non-HTTPS update URL".to_string());
        }

        let wide_url: Vec<u16> = url.encode_utf16().collect();
        let mut host_buf = [0u16; 256];
        let mut path_buf = [0u16; 2048];
        let mut extra_buf = [0u16; 512];

        let mut parts = URL_COMPONENTS {
            dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
            lpszHostName: PWSTR(host_buf.as_mut_ptr()),
            dwHostNameLength: host_buf.len() as u32,
            lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
            dwUrlPathLength: path_buf.len() as u32,
            lpszExtraInfo: PWSTR(extra_buf.as_mut_ptr()),
            dwExtraInfoLength: extra_buf.len() as u32,
            ..Default::default()
        };

        unsafe { WinHttpCrackUrl(&wide_url, 0, &mut parts) }
            .map_err(|err| format!("WinHttpCrackUrl: {err}"))?;

        if parts.nScheme != INTERNET_SCHEME_HTTPS {
            return Err("update URL must use HTTPS".to_string());
        }

        let mut host: Vec<u16> = host_buf[..parts.dwHostNameLength as usize].to_vec();
        host.push(0);

        let mut full_path: Vec<u16> = path_buf[..parts.dwUrlPathLength as usize].to_vec();
        full_path.extend_from_slice(&extra_buf[..parts.dwExtraInfoLength as usize]);
        if full_path.is_empty() {
            full_path.push(b'/' as u16);
        }
        full_path.push(0);

        let session = HInternet(unsafe {
            WinHttpOpen(
                w!("WindowsAudioSwitcher"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        });
        if session.0.is_null() {
            return Err(format!(
                "WinHttpOpen: {}",
                windows::core::Error::from_thread()
            ));
        }
        let _ = unsafe { WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000) };

        let connect =
            HInternet(unsafe { WinHttpConnect(session.0, PCWSTR(host.as_ptr()), parts.nPort, 0) });
        if connect.0.is_null() {
            return Err(format!(
                "WinHttpConnect: {}",
                windows::core::Error::from_thread()
            ));
        }

        let request = HInternet(unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                PCWSTR(full_path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        });
        if request.0.is_null() {
            return Err(format!(
                "WinHttpOpenRequest: {}",
                windows::core::Error::from_thread()
            ));
        }

        unsafe { WinHttpSendRequest(request.0, None, None, 0, 0, 0) }
            .map_err(|err| format!("WinHttpSendRequest: {err}"))?;

        unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
            .map_err(|err| format!("WinHttpReceiveResponse: {err}"))?;

        let mut status_code = 0u32;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status_code as *mut u32 as *mut c_void),
                &mut status_len,
                std::ptr::null_mut(),
            )
        }
        .map_err(|err| format!("WinHttpQueryHeaders: {err}"))?;

        if status_code != 200 {
            return Err(format!("HTTP {status_code}"));
        }

        let mut body = Vec::new();
        loop {
            let mut available = 0u32;
            unsafe { WinHttpQueryDataAvailable(request.0, &mut available) }
                .map_err(|err| format!("WinHttpQueryDataAvailable: {err}"))?;
            if available == 0 {
                break;
            }
            if body.len().saturating_add(available as usize) > max_bytes {
                return Err(format!("response exceeded {max_bytes} byte limit"));
            }

            let start = body.len();
            body.resize(start + available as usize, 0);
            let mut read = 0u32;
            unsafe {
                WinHttpReadData(
                    request.0,
                    body[start..].as_mut_ptr() as *mut c_void,
                    available,
                    &mut read,
                )
            }
            .map_err(|err| format!("WinHttpReadData: {err}"))?;
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }

        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_pubkey_decodes_cleanly() {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(UPDATER_PUBKEY_B64)
            .expect("valid base64 pubkey");
        let text = String::from_utf8(raw).expect("valid utf8 pubkey");
        PublicKey::decode(&text).expect("valid minisign pubkey");
    }

    #[test]
    fn semver_comparison_handles_v_prefix_and_prereleases() {
        assert!(is_newer_version("1.0.0", "1.0.1").unwrap());
        assert!(is_newer_version("1.0.0", "v1.1.0").unwrap());
        assert!(!is_newer_version("1.0.6", "1.0.6").unwrap());
        assert!(!is_newer_version("1.0.6", "1.0.5").unwrap());
        assert!(is_newer_version("1.0.6-1", "1.0.6").unwrap());
        assert!(!is_newer_version("1.0.6", "1.0.6-1").unwrap());
    }

    #[test]
    fn rejects_invalid_signature() {
        let err = verify_signature(b"hello", "not-valid-base64!!!", UPDATER_PUBKEY_B64)
            .expect_err("corrupt signature must fail");
        assert!(err.contains("base64"));
    }
}
