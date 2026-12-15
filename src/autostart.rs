//! Per-user Windows Scheduled Task autostart (Normal priority, immediate logon).
//!
//! Unlike `HKCU\...\Run`, a per-user `LogonTrigger` Scheduled Task bypasses
//! Windows Explorer's ~10-second `StartupDelayInMSec` throttling while still
//! requiring no administrator privileges.
//!
//! Because Windows defaults Scheduled Tasks to Below Normal priority (`7`),
//! we explicitly set `<Priority>5</Priority>` (Normal), disable battery
//! restrictions so laptops still autostart on battery, and set
//! `<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>` so Windows never kills the
//! tray app after 72 hours.

#[cfg(target_os = "windows")]
pub use windows_impl::{disable, enable, is_enabled, sync_on_startup};

#[cfg(not(target_os = "windows"))]
pub fn is_enabled() -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn enable() -> Result<(), String> {
    Err("Windows Audio Switcher requires Windows".to_string())
}

#[cfg(not(target_os = "windows"))]
pub fn disable() -> Result<(), String> {
    Err("Windows Audio Switcher requires Windows".to_string())
}

#[cfg(not(target_os = "windows"))]
pub fn sync_on_startup() -> bool {
    false
}

/// Escape characters that are special in XML element text.
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Build the per-user Scheduled Task XML definition.
pub fn build_task_xml(user_sid: &str, exe_path: &str) -> String {
    let sid = xml_escape(user_sid);
    let exe = xml_escape(exe_path);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Launch Windows Audio Switcher at user logon</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{sid}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
    </Exec>
  </Actions>
</Task>"#
    )
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::{build_task_xml, xml_escape};
    use crate::audio::ComGuard;
    use crate::log::log_line;

    use std::ffi::c_void;
    use windows::core::{w, BSTR, PCWSTR, PWSTR};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, HLOCAL,
    };
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SAM_FLAGS,
    };
    use windows::Win32::System::TaskScheduler::{
        IRegisteredTask, ITaskFolder, ITaskService, TaskScheduler, TASK_CREATE_OR_UPDATE,
        TASK_LOGON_INTERACTIVE_TOKEN,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const TASK_NAME: &str = "Windows Audio Switcher";
    const LEGACY_RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    const LEGACY_APPROVED_KEY: PCWSTR =
        w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
    const LEGACY_VALUE_NAME: PCWSTR = w!("Windows Audio Switcher");

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    fn root_task_folder() -> Result<ITaskFolder, String> {
        let service: ITaskService =
            unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }
                .map_err(|err| format!("CoCreateInstance(TaskScheduler): {err}"))?;
        let empty = VARIANT::default();
        unsafe { service.Connect(&empty, &empty, &empty, &empty) }
            .map_err(|err| format!("ITaskService::Connect: {err}"))?;
        unsafe { service.GetFolder(&BSTR::from("\\")) }
            .map_err(|err| format!("ITaskService::GetFolder: {err}"))
    }

    fn current_user_sid() -> Result<String, String> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .map_err(|err| format!("OpenProcessToken: {err}"))?;
        let _token_guard = HandleGuard(token);

        let mut needed = 0u32;
        let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
        if needed == 0 {
            return Err("GetTokenInformation returned 0 buffer size".to_string());
        }

        let mut buf = vec![0u8; needed as usize];
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr() as *mut c_void),
                needed,
                &mut needed,
            )
        }
        .map_err(|err| format!("GetTokenInformation(TokenUser): {err}"))?;

        let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let mut sid_pwstr = PWSTR::null();
        unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_pwstr) }
            .map_err(|err| format!("ConvertSidToStringSidW: {err}"))?;

        let sid = String::from_utf16_lossy(unsafe { sid_pwstr.as_wide() });
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sid_pwstr.0 as *mut c_void)));
        }
        Ok(sid)
    }

    fn current_exe_string() -> Result<String, String> {
        let path = std::env::current_exe().map_err(|err| format!("current_exe: {err}"))?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// Keeps the COM apartment alive while the task interface is in use.
    /// Fields drop in declaration order: `task` is released before `_com`
    /// calls `CoUninitialize`.
    struct EnabledTask {
        task: IRegisteredTask,
        _com: ComGuard,
    }

    fn get_enabled_task() -> Option<EnabledTask> {
        let com = ComGuard::new().ok()?;
        let folder = root_task_folder().ok()?;
        let task = unsafe { folder.GetTask(&BSTR::from(TASK_NAME)) }.ok()?;
        let enabled = unsafe { task.Enabled() }.ok()?.as_bool();
        if enabled {
            Some(EnabledTask { task, _com: com })
        } else {
            None
        }
    }

    /// True if the Scheduled Task exists and is enabled.
    pub fn is_enabled() -> bool {
        get_enabled_task().is_some()
    }

    /// Register (or update) the per-user Logon Scheduled Task and clean up any
    /// legacy `HKCU\...\Run` entry.
    pub fn enable() -> Result<(), String> {
        let _com = ComGuard::new()?;
        let folder = root_task_folder()?;
        let sid = current_user_sid()?;
        let exe = current_exe_string()?;
        let xml = build_task_xml(&sid, &exe);
        let empty = VARIANT::default();

        unsafe {
            folder.RegisterTask(
                &BSTR::from(TASK_NAME),
                &BSTR::from(xml),
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )
        }
        .map_err(|err| format!("ITaskFolder::RegisterTask: {err}"))?;

        remove_legacy_run_entry();
        Ok(())
    }

    /// Delete the Scheduled Task (and any legacy `HKCU\...\Run` entry).
    pub fn disable() -> Result<(), String> {
        let _com = ComGuard::new()?;
        let folder = root_task_folder()?;
        if let Err(err) = unsafe { folder.DeleteTask(&BSTR::from(TASK_NAME), 0) } {
            // 0x80070002 = HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND): already absent.
            let not_found = 0x8007_0002u32 as i32;
            if err.code().0 != not_found {
                return Err(format!("ITaskFolder::DeleteTask: {err}"));
            }
        }
        remove_legacy_run_entry();
        Ok(())
    }

    /// On startup:
    /// 1. Migrate any legacy `HKCU\...\Run` entry (from Tauri v1.0.x) to the
    ///    new Scheduled Task so upgrades inherit the user's autostart choice.
    /// 2. If the Scheduled Task is enabled but points to a stale executable
    ///    path, refresh it in place.
    ///
    /// Returns whether autostart is enabled so the tray can cache it without
    /// re-querying Task Scheduler on every menu open.
    pub fn sync_on_startup() -> bool {
        if let Some(was_enabled) = check_legacy_run_entry() {
            if was_enabled {
                match enable() {
                    Ok(_) => {
                        log_line("autostart: migrated legacy HKCU\\Run entry to Scheduled Task");
                        return true;
                    }
                    Err(err) => {
                        log_line(&format!(
                            "autostart: failed to migrate legacy Run entry: {err}"
                        ));
                        return get_enabled_task().is_some();
                    }
                }
            } else {
                remove_legacy_run_entry();
            }
        }

        // Refresh path if task exists, is enabled, and points somewhere else.
        let Some(enabled_task) = get_enabled_task() else {
            return false;
        };
        let Ok(exe) = current_exe_string() else {
            return true;
        };
        let expected_tag = format!("<Command>{}</Command>", xml_escape(&exe));
        let xml_matches = unsafe { enabled_task.task.Xml() }
            .map(|bstr| bstr.to_string().contains(&expected_tag))
            .unwrap_or(false);
        if !xml_matches {
            if let Err(err) = enable() {
                log_line(&format!("autostart: failed to refresh task exe path: {err}"));
            } else {
                log_line("autostart: refreshed Scheduled Task path");
            }
        }
        true
    }

    fn open_hkcu(subkey: PCWSTR, access: REG_SAM_FLAGS) -> Option<RegKeyGuard> {
        let mut hkey = HKEY::default();
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), access, &mut hkey) };
        (status == ERROR_SUCCESS).then_some(RegKeyGuard(hkey))
    }

    /// Returns `Some(true)` if the legacy `HKCU\...\Run` value exists and is
    /// approved/enabled, `Some(false)` if it exists but was disabled in Task
    /// Manager (`StartupApproved\Run`), or `None` if absent.
    fn check_legacy_run_entry() -> Option<bool> {
        let hkey = open_hkcu(LEGACY_RUN_KEY, KEY_QUERY_VALUE)?;
        let exists = unsafe {
            RegQueryValueExW(hkey.0, LEGACY_VALUE_NAME, None, None, None, None)
        } == ERROR_SUCCESS;
        if !exists {
            return None;
        }

        // Check Task Manager's StartupApproved\Run binary flag (first byte odd = disabled).
        if let Some(approved) = open_hkcu(LEGACY_APPROVED_KEY, KEY_QUERY_VALUE) {
            let mut data = [0u8; 16];
            let mut size = data.len() as u32;
            if unsafe {
                RegQueryValueExW(
                    approved.0,
                    LEGACY_VALUE_NAME,
                    None,
                    None,
                    Some(data.as_mut_ptr()),
                    Some(&mut size),
                )
            } == ERROR_SUCCESS
                && size > 0
                && (data[0] & 1) == 1
            {
                return Some(false);
            }
        }

        Some(true)
    }

    fn remove_legacy_run_entry() {
        for subkey in [LEGACY_RUN_KEY, LEGACY_APPROVED_KEY] {
            if let Some(hkey) = open_hkcu(subkey, KEY_SET_VALUE) {
                let res = unsafe { RegDeleteValueW(hkey.0, LEGACY_VALUE_NAME) };
                if res != ERROR_SUCCESS && res != ERROR_FILE_NOT_FOUND {
                    log_line(&format!("autostart: failed to clean legacy Run value: {res:?}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escapes_special_characters() {
        assert_eq!(
            xml_escape(r#"C:\Users\A&B\<test>\"app"'s.exe"#),
            r#"C:\Users\A&amp;B\&lt;test&gt;\&quot;app&quot;&apos;s.exe"#
        );
    }

    #[test]
    fn task_xml_sets_normal_priority_and_no_battery_or_time_limits() {
        let xml = build_task_xml("S-1-5-21-1234", r"C:\Apps\Windows Audio Switcher.exe");
        assert!(xml.contains("<Priority>5</Priority>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<UserId>S-1-5-21-1234</UserId>"));
        assert!(xml.contains(r"<Command>C:\Apps\Windows Audio Switcher.exe</Command>"));
    }
}
