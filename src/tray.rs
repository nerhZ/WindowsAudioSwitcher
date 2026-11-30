//! Pure Win32 system-tray window, on-demand context menu, starred-device
//! cycler (global hotkey + middle-click), active-device tooltip, and live
//! Light/Dark theme tracking.
//!
//! Architecture:
//! - Single STA main thread handles Win32 messages, Core Audio enumeration,
//!   switching, and `IMMNotificationClient` tooltip updates (0 extra threads
//!   at idle, 0 idle CPU wakeups).
//! - Menu is built fresh on click and positioned cleanly inside `rcWork` via
//!   `TrackPopupMenuEx` (zero taskbar overlap, zero flicker).

#[cfg(target_os = "windows")]
pub use windows_impl::run;

#[cfg(not(target_os = "windows"))]
pub fn run() -> Result<(), String> {
    Err("Windows Audio Switcher requires Windows".to_string())
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    use windows::core::{w, PCSTR, PCWSTR};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
        VK_CONTROL, VK_SHIFT,
    };
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND,
        NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
        DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics,
        GetWindowLongPtrW, KillTimer, LoadImageW, PostMessageW, PostQuitMessage, RegisterClassExW,
        RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TrackPopupMenuEx,
        TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
        MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SM_CXSMICON,
        SM_CYSMICON, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        TPM_TOPALIGN, TRACK_POPUP_MENU_FLAGS, WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_HOTKEY,
        WM_LBUTTONUP, WM_MBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };

    use crate::audio::{AudioDevice, AudioEngine, ComGuard};
    use crate::autostart;
    use crate::hotkey::{self, CaptureResult};
    use crate::log::log_line;
    use crate::settings::{self, HotkeyConfig};
    use crate::updater::{self, ManualCheckResult};

    /// Window class name — also used by the NSIS installer to send `WM_CLOSE`
    /// to a running instance before updating.
    const WINDOW_CLASS: PCWSTR = w!("WindowsAudioSwitcherTrayWnd");
    const APP_TITLE: PCWSTR = w!("Windows Audio Switcher");

    const TRAY_ICON_ID: u32 = 1;
    const HOTKEY_CYCLE_ID: i32 = 1;
    const TIMER_RETRY_TRAY: usize = 1;
    const RETRY_INTERVAL_MS: u32 = 500;

    const WM_TRAYICON: u32 = WM_APP + 1;
    const WM_UPDATE_TOOLTIP: u32 = WM_APP + 2;
    const WM_SHOW_BALLOON: u32 = WM_APP + 3;

    // Menu command IDs (non-overlapping ranges).
    const CMD_AUTOSTART: u32 = 1;
    const CMD_UPDATE_CHECK_STARTUP: u32 = 2;
    const CMD_AUTO_SYNC_ROLES: u32 = 3;
    const CMD_SET_HOTKEY: u32 = 4;
    const CMD_CHECK_UPDATES_NOW: u32 = 5;
    const CMD_CLEAR_STARS: u32 = 6;
    const CMD_UNHIDE_ALL: u32 = 7;
    const CMD_QUIT: u32 = 8;

    const AUTO_SYNC_COOLDOWN: Duration = Duration::from_secs(2);

    const CMD_DEVICE_BASE: u32 = 1_000;
    const CMD_STAR_BASE: u32 = 2_000;
    const CMD_UNHIDE_BASE: u32 = 3_000;

    struct BalloonPayload {
        title: String,
        body: String,
    }

    struct TrayState {
        hwnd: HWND,
        icon: HICON,
        taskbar_created_msg: u32,
        tray_added: bool,
        add_error_logged: bool,
        menu_open: bool,
        hotkey_dialog_open: bool,
        hotkey_registered: bool,
        tooltip: String,
        previous_device_id: Option<String>,
        last_known_default_id: Option<String>,
        last_auto_sync: Option<(String, Instant)>,
        audio: Option<AudioEngine>,
    }

    impl Drop for TrayState {
        fn drop(&mut self) {
            self.unregister_hotkey();
            self.remove_tray_icon();
            if !self.icon.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(self.icon);
                }
            }
        }
    }

    impl TrayState {
        fn notify_data(&self) -> NOTIFYICONDATAW {
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_ICON_ID,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAYICON,
                hIcon: self.icon,
                ..Default::default()
            };
            copy_wide_truncated(&self.tooltip, &mut nid.szTip);
            nid
        }

        fn add_tray_icon(&mut self) -> bool {
            let nid = self.notify_data();
            let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
            if ok {
                self.tray_added = true;
                self.add_error_logged = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_RETRY_TRAY);
                }
            } else if !self.add_error_logged {
                self.add_error_logged = true;
                log_line(&format!(
                    "tray: Shell_NotifyIconW(NIM_ADD) failed (will retry): {}",
                    windows::core::Error::from_thread(),
                ));
            }
            ok
        }

        fn remove_tray_icon(&mut self) {
            if self.tray_added {
                let nid = self.notify_data();
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                }
                self.tray_added = false;
            }
        }

        fn refresh_tooltip(&mut self) {
            let active_name = self
                .audio
                .as_ref()
                .and_then(|engine| engine.default_device_name());

            let next_tip = match active_name {
                Some(name) if !name.is_empty() => format!("{name}\nWindows Audio Switcher"),
                _ => "Windows Audio Switcher".to_string(),
            };

            if next_tip == self.tooltip {
                return;
            }
            self.tooltip = next_tip;

            if self.tray_added {
                let mut nid = self.notify_data();
                nid.uFlags = NIF_TIP;
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
            }
        }

        /// When enabled, unify Console/Multimedia/Communications whenever an
        /// external change (e.g. Bluetooth reconnect or Windows flyout) leaves
        /// the three roles pointing at different endpoints.
        fn sync_split_roles_if_needed(&mut self) {
            if !settings::auto_sync_roles_enabled() {
                return;
            }
            let Some(engine) = &self.audio else {
                return;
            };
            let Some(target_id) = engine.split_role_target() else {
                return;
            };
            if let Some((last_id, when)) = &self.last_auto_sync {
                if last_id.eq_ignore_ascii_case(&target_id) && when.elapsed() < AUTO_SYNC_COOLDOWN {
                    return;
                }
            }
            self.last_auto_sync = Some((target_id.clone(), Instant::now()));
            match engine.set_default(&target_id) {
                Ok(_) => {
                    self.last_known_default_id = Some(target_id);
                    log_line("audio: auto-synced split roles");
                    self.refresh_tooltip();
                }
                Err(err) => log_line(&format!("audio: auto-sync split roles failed: {err}")),
            }
        }

        fn show_balloon(&self, title: &str, body: &str) {
            if !self.tray_added {
                return;
            }
            let mut nid = self.notify_data();
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
            copy_wide_truncated(title, &mut nid.szInfoTitle);
            copy_wide_truncated(body, &mut nid.szInfo);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }

        fn unregister_hotkey(&mut self) {
            if self.hotkey_registered {
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_CYCLE_ID);
                }
                self.hotkey_registered = false;
            }
        }

        fn apply_hotkey(&mut self, config: Option<HotkeyConfig>, notify_on_error: bool) {
            self.unregister_hotkey();
            let Some(hk) = config else {
                return;
            };
            let mods = HOT_KEY_MODIFIERS(hk.modifiers | MOD_NOREPEAT.0);
            match unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_CYCLE_ID, mods, hk.vk) } {
                Ok(_) => {
                    self.hotkey_registered = true;
                    log_line(&format!("hotkey: registered {}", hk.display_label()));
                }
                Err(err) => {
                    log_line(&format!(
                        "hotkey: failed to register {}: {err}",
                        hk.display_label()
                    ));
                    if notify_on_error {
                        self.show_balloon(
                            "Hotkey Unavailable",
                            &format!(
                                "Could not register {} — another app may already be using it.",
                                hk.display_label()
                            ),
                        );
                    }
                }
            }
        }

        fn switch_to_device(&mut self, target_id: &str, target_name: &str, current_id: Option<&str>) {
            let Some(engine) = &self.audio else {
                return;
            };
            if let Some(cur) = current_id {
                if !cur.eq_ignore_ascii_case(target_id) {
                    self.previous_device_id = Some(cur.to_string());
                }
            } else if let Some(last) = &self.last_known_default_id {
                if !last.eq_ignore_ascii_case(target_id) {
                    self.previous_device_id = Some(last.clone());
                }
            }

            if let Err(err) = engine.set_default(target_id) {
                log_line(&format!("audio: switch to '{target_name}' failed: {err}"));
            } else {
                self.last_known_default_id = Some(target_id.to_string());
                self.refresh_tooltip();
            }
        }

        /// Cycle to the next starred device (or toggle last 2 / next visible
        /// device if fewer than 2 active devices are starred).
        fn cycle_device(&mut self) {
            let devices = self
                .audio
                .as_ref()
                .and_then(|e| e.list_devices().ok())
                .unwrap_or_default();
            if devices.len() < 2 {
                return;
            }

            let active_ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
            let current_default = devices
                .iter()
                .find(|d| d.is_default() || d.is_default_console)
                .map(|d| d.id.clone());

            let snap = settings::snapshot();
            let Some(next_id) = settings::pick_next_cycle_target(
                &active_ids,
                current_default.as_deref(),
                self.previous_device_id.as_deref(),
                &snap,
            ) else {
                return;
            };

            if let Some(target) = devices
                .iter()
                .find(|d| d.id.eq_ignore_ascii_case(&next_id))
            {
                self.switch_to_device(&target.id, &target.name, current_default.as_deref());
            }
        }

        fn open_hotkey_dialog(&mut self) {
            if self.hotkey_dialog_open {
                return;
            }
            self.hotkey_dialog_open = true;
            // Temporarily unregister so pressing the existing hotkey doesn't
            // trigger a device cycle while the user is re-binding it.
            let existing = settings::cycle_hotkey();
            self.unregister_hotkey();

            match hotkey::capture_hotkey(existing) {
                CaptureResult::Set(hk) => {
                    settings::set_cycle_hotkey(Some(hk));
                    self.apply_hotkey(Some(hk), true);
                }
                CaptureResult::Cleared => {
                    settings::set_cycle_hotkey(None);
                    log_line("hotkey: cleared");
                }
                CaptureResult::Cancelled => {
                    self.apply_hotkey(existing, false);
                }
            }
            self.hotkey_dialog_open = false;
        }

        fn show_context_menu(&mut self) {
            if self.menu_open || self.hotkey_dialog_open {
                unsafe {
                    let _ = SetForegroundWindow(self.hwnd);
                }
                return;
            }
            self.menu_open = true;

            let devices = self
                .audio
                .as_ref()
                .and_then(|engine| match engine.list_devices() {
                    Ok(list) => Some(list),
                    Err(err) => {
                        log_line(&format!("audio: list_devices failed: {err}"));
                        None
                    }
                })
                .unwrap_or_default();

            let snap = settings::snapshot();
            let current_default_id = devices
                .iter()
                .find(|d| d.is_default() || d.is_default_console)
                .map(|d| d.id.clone());
            if current_default_id.is_some() {
                self.last_known_default_id = current_default_id.clone();
            }

            let visible_devices: Vec<&AudioDevice> = devices
                .iter()
                .filter(|d| !settings::is_hidden(&snap, &d.id))
                .collect();

            // Hidden entries: prefer live friendly name, fall back to saved name.
            let hidden_entries: Vec<(String, String)> = snap
                .hidden_devices
                .iter()
                .map(|hidden| {
                    let label = devices
                        .iter()
                        .find(|d| d.id.eq_ignore_ascii_case(&hidden.id))
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| {
                            if hidden.name.is_empty() {
                                "Disconnected device".to_string()
                            } else {
                                format!("{} (disconnected)", hidden.name)
                            }
                        });
                    (hidden.id.clone(), label)
                })
                .collect();

            let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else {
                self.menu_open = false;
                return;
            };

            unsafe {
                // 1. Visible audio devices right at the top.
                if visible_devices.is_empty() {
                    let msg = if devices.is_empty() {
                        "No playback devices found"
                    } else {
                        "All devices hidden (open Settings \u{25B8} Hidden)"
                    };
                    append_str(hmenu, MF_STRING | MF_GRAYED, 0, msg);
                } else {
                    for (idx, device) in visible_devices.iter().enumerate() {
                        let starred = settings::is_starred(&snap, &device.id);
                        let label = if starred {
                            format!("\u{2605} {}", device.name)
                        } else {
                            device.name.clone()
                        };
                        let flags = MF_STRING
                            | if device.is_default() {
                                MF_CHECKED
                            } else {
                                MF_UNCHECKED
                            };
                        append_str(hmenu, flags, (CMD_DEVICE_BASE + idx as u32) as usize, &label);
                    }
                }

                let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

                // 2. Compact Settings submenu.
                if let Ok(settings_menu) = CreatePopupMenu() {
                    let autostart_flags = MF_STRING
                        | if autostart::is_enabled() {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        };
                    append_str(
                        settings_menu,
                        autostart_flags,
                        CMD_AUTOSTART as usize,
                        "Start with Windows",
                    );

                    let update_flags = MF_STRING
                        | if snap.update_check_on_startup {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        };
                    append_str(
                        settings_menu,
                        update_flags,
                        CMD_UPDATE_CHECK_STARTUP as usize,
                        "Check for updates on startup",
                    );

                    let sync_flags = MF_STRING
                        | if snap.auto_sync_roles {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        };
                    append_str(
                        settings_menu,
                        sync_flags,
                        CMD_AUTO_SYNC_ROLES as usize,
                        "Auto-sync split roles",
                    );

                    let _ = AppendMenuW(settings_menu, MF_SEPARATOR, 0, PCWSTR::null());

                    let hk_label = match snap.cycle_hotkey {
                        Some(hk) => format!("Cycle hotkey: {}...", hk.display_label()),
                        None => "Cycle hotkey: None...".to_string(),
                    };
                    append_str(settings_menu, MF_STRING, CMD_SET_HOTKEY as usize, &hk_label);

                    // Starred devices submenu (also Ctrl+Click on main list).
                    if let Ok(star_menu) = CreatePopupMenu() {
                        if visible_devices.is_empty() {
                            append_str(
                                star_menu,
                                MF_STRING | MF_GRAYED,
                                0,
                                "No visible devices",
                            );
                        } else {
                            for (idx, device) in visible_devices.iter().enumerate() {
                                let flags = MF_STRING
                                    | if settings::is_starred(&snap, &device.id) {
                                        MF_CHECKED
                                    } else {
                                        MF_UNCHECKED
                                    };
                                append_str(
                                    star_menu,
                                    flags,
                                    (CMD_STAR_BASE + idx as u32) as usize,
                                    &device.name,
                                );
                            }
                            if !snap.starred_devices.is_empty() {
                                let _ = AppendMenuW(star_menu, MF_SEPARATOR, 0, PCWSTR::null());
                                append_str(
                                    star_menu,
                                    MF_STRING,
                                    CMD_CLEAR_STARS as usize,
                                    "Clear all stars",
                                );
                            }
                        }
                        let star_title = if snap.starred_devices.is_empty() {
                            "Cycle devices (Ctrl+Click)".to_string()
                        } else {
                            format!("Cycle devices ({})", snap.starred_devices.len())
                        };
                        append_submenu(settings_menu, star_menu, &star_title);
                    }

                    // Hidden devices submenu — only shown when >= 1 device is hidden.
                    if !hidden_entries.is_empty() {
                        if let Ok(hidden_menu) = CreatePopupMenu() {
                            for (idx, (_, label)) in hidden_entries.iter().enumerate() {
                                append_str(
                                    hidden_menu,
                                    MF_STRING,
                                    (CMD_UNHIDE_BASE + idx as u32) as usize,
                                    label,
                                );
                            }
                            let _ = AppendMenuW(hidden_menu, MF_SEPARATOR, 0, PCWSTR::null());
                            append_str(
                                hidden_menu,
                                MF_STRING,
                                CMD_UNHIDE_ALL as usize,
                                "Show all hidden devices",
                            );
                            append_submenu(
                                settings_menu,
                                hidden_menu,
                                &format!("Hidden devices ({})", hidden_entries.len()),
                            );
                        }
                    }

                    let _ = AppendMenuW(settings_menu, MF_SEPARATOR, 0, PCWSTR::null());
                    append_str(
                        settings_menu,
                        MF_STRING,
                        CMD_CHECK_UPDATES_NOW as usize,
                        &format!("Check for updates now (v{})", env!("CARGO_PKG_VERSION")),
                    );

                    append_submenu(hmenu, settings_menu, "Settings");
                }

                // 3. Quit.
                append_str(hmenu, MF_STRING, CMD_QUIT as usize, "Quit");
            }

            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            let (x, y, align_flags) = clamped_menu_anchor(pt);

            let cmd = unsafe {
                let _ = SetForegroundWindow(self.hwnd);
                let selected = TrackPopupMenuEx(
                    hmenu,
                    (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY | align_flags).0,
                    x,
                    y,
                    self.hwnd,
                    None,
                );
                let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                let _ = DestroyMenu(hmenu);
                selected.0 as u32
            };

            // Sample Shift / Ctrl immediately after menu selection returns.
            let shift_held = unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 };
            let ctrl_held = unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 };

            self.menu_open = false;

            match cmd {
                0 => {}
                CMD_AUTOSTART => {
                    let enabled = autostart::is_enabled();
                    let res = if enabled {
                        autostart::disable()
                    } else {
                        autostart::enable()
                    };
                    match res {
                        Ok(_) => log_line(&format!(
                            "autostart: {}",
                            if enabled { "disabled" } else { "enabled" }
                        )),
                        Err(err) => log_line(&format!(
                            "autostart: {} failed: {err}",
                            if enabled { "disable" } else { "enable" }
                        )),
                    }
                }
                CMD_UPDATE_CHECK_STARTUP => {
                    let next = !settings::update_check_enabled();
                    settings::set_update_check_enabled(next);
                    log_line(&format!(
                        "update check on startup: {}",
                        if next { "enabled" } else { "disabled" }
                    ));
                }
                CMD_AUTO_SYNC_ROLES => {
                    let next = !settings::auto_sync_roles_enabled();
                    settings::set_auto_sync_roles_enabled(next);
                    log_line(&format!(
                        "auto-sync split roles: {}",
                        if next { "enabled" } else { "disabled" }
                    ));
                    if next {
                        self.sync_split_roles_if_needed();
                    }
                }
                CMD_SET_HOTKEY => {
                    self.open_hotkey_dialog();
                }
                CMD_CLEAR_STARS => {
                    settings::clear_starred();
                }
                CMD_UNHIDE_ALL => {
                    settings::unhide_all();
                }
                CMD_CHECK_UPDATES_NOW => {
                    let hwnd_raw = self.hwnd.0 as usize;
                    let hwnd_exit = hwnd_raw;
                    updater::spawn_manual_check(
                        move |result| {
                            let (title, body) = match result {
                                ManualCheckResult::UpToDate(v) => (
                                    "Windows Audio Switcher".to_string(),
                                    format!("You're up to date (v{v})."),
                                ),
                                ManualCheckResult::Installing(v) => (
                                    "Updating Windows Audio Switcher".to_string(),
                                    format!("Installing v{v}..."),
                                ),
                                ManualCheckResult::SkippedLocalBuild => (
                                    "Windows Audio Switcher".to_string(),
                                    format!(
                                        "Local dev build (v{}) — auto-update skipped.",
                                        env!("CARGO_PKG_VERSION")
                                    ),
                                ),
                                ManualCheckResult::AlreadyChecking => (
                                    "Windows Audio Switcher".to_string(),
                                    "An update check is already in progress.".to_string(),
                                ),
                                ManualCheckResult::Failed(err) => (
                                    "Update Check Failed".to_string(),
                                    err,
                                ),
                            };
                            let payload = Box::into_raw(Box::new(BalloonPayload { title, body }));
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(hwnd_raw as *mut c_void)),
                                    WM_SHOW_BALLOON,
                                    WPARAM(0),
                                    LPARAM(payload as isize),
                                );
                            }
                        },
                        move || unsafe {
                            let _ = PostMessageW(
                                Some(HWND(hwnd_exit as *mut c_void)),
                                WM_CLOSE,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        },
                    );
                }
                CMD_QUIT => unsafe {
                    let _ = DestroyWindow(self.hwnd);
                },
                id if (CMD_DEVICE_BASE..CMD_STAR_BASE).contains(&id) => {
                    let idx = (id - CMD_DEVICE_BASE) as usize;
                    if let Some(device) = visible_devices.get(idx) {
                        if shift_held {
                            settings::hide_device(&device.id, &device.name);
                            log_line(&format!("devices: hid '{}'", device.name));
                        } else if ctrl_held {
                            let starred = settings::toggle_starred(&device.id);
                            log_line(&format!(
                                "devices: {} '{}'",
                                if starred { "starred" } else { "unstarred" },
                                device.name
                            ));
                        } else {
                            self.switch_to_device(
                                &device.id,
                                &device.name,
                                current_default_id.as_deref(),
                            );
                        }
                    }
                }
                id if (CMD_STAR_BASE..CMD_UNHIDE_BASE).contains(&id) => {
                    let idx = (id - CMD_STAR_BASE) as usize;
                    if let Some(device) = visible_devices.get(idx) {
                        let starred = settings::toggle_starred(&device.id);
                        log_line(&format!(
                            "devices: {} '{}'",
                            if starred { "starred" } else { "unstarred" },
                            device.name
                        ));
                    }
                }
                id if id >= CMD_UNHIDE_BASE => {
                    let idx = (id - CMD_UNHIDE_BASE) as usize;
                    if let Some((hidden_id, label)) = hidden_entries.get(idx) {
                        settings::unhide_device(hidden_id);
                        log_line(&format!("devices: restored '{label}'"));
                    }
                }
                _ => {}
            }
        }
    }

    /// Copy `text` into a fixed Win32 UTF-16 buffer, always leaving a trailing NUL.
    fn copy_wide_truncated(text: &str, dest: &mut [u16]) {
        dest.fill(0);
        if dest.is_empty() {
            return;
        }
        let max = dest.len() - 1;
        for (slot, unit) in dest[..max].iter_mut().zip(text.encode_utf16()) {
            *slot = unit;
        }
    }

    /// Append a string menu item with `&` escaped to `&&` so device names render literally.
    unsafe fn append_str(
        hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU,
        flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
        id: usize,
        text: &str,
    ) {
        let wide: Vec<u16> = text
            .replace('&', "&&")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = AppendMenuW(hmenu, flags, id, PCWSTR(wide.as_ptr()));
    }

    unsafe fn append_submenu(
        parent: windows::Win32::UI::WindowsAndMessaging::HMENU,
        submenu: windows::Win32::UI::WindowsAndMessaging::HMENU,
        title: &str,
    ) {
        append_str(parent, MF_POPUP, submenu.0 as usize, title);
    }

    /// Anchor the popup cleanly inside the monitor's work area (screen minus
    /// taskbar) before showing it, so it never overlaps the taskbar or gets
    /// clipped behind a fullscreen window.
    fn clamped_menu_anchor(pt: POINT) -> (i32, i32, TRACK_POPUP_MENU_FLAGS) {
        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
            return (pt.x, pt.y, TPM_LEFTALIGN | TPM_BOTTOMALIGN);
        }

        let work = info.rcWork;
        let x = pt.x.clamp(work.left, work.right);
        if pt.y >= work.bottom {
            (x, work.bottom, TPM_LEFTALIGN | TPM_BOTTOMALIGN)
        } else if pt.y <= work.top {
            (x, work.top, TPM_LEFTALIGN | TPM_TOPALIGN)
        } else {
            (x, pt.y, TPM_LEFTALIGN | TPM_BOTTOMALIGN)
        }
    }

    /// Enable native Windows 10/11 dark-mode context menu rendering when the
    /// user's OS theme is dark (no-op on older Windows builds).
    fn enable_dark_mode_menus() {
        unsafe {
            let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) else {
                return;
            };
            // Ordinal 135: SetPreferredAppMode(AllowDark = 1)
            if let Some(proc) = GetProcAddress(uxtheme, PCSTR(135 as *const u8)) {
                let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(proc);
                let _ = set_mode(1);
            }
            // Ordinal 136: FlushMenuThemes()
            if let Some(proc) = GetProcAddress(uxtheme, PCSTR(136 as *const u8)) {
                let flush: unsafe extern "system" fn() = std::mem::transmute(proc);
                flush();
            }
        }
    }

    /// Refresh Win32 menu themes live when Windows toggles Light/Dark mode.
    fn flush_menu_themes() {
        unsafe {
            let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) else {
                return;
            };
            if let Some(proc) = GetProcAddress(uxtheme, PCSTR(136 as *const u8)) {
                let flush: unsafe extern "system" fn() = std::mem::transmute(proc);
                flush();
            }
        }
    }

    fn load_tray_icon(hinstance: HINSTANCE) -> HICON {
        unsafe {
            let cx = GetSystemMetrics(SM_CXSMICON);
            let cy = GetSystemMetrics(SM_CYSMICON);
            // MAKEINTRESOURCEW(1): integer resource ID 1 embedded by build.rs.
            #[allow(clippy::manual_dangling_ptr)]
            let icon_res = PCWSTR(1usize as *const u16);
            LoadImageW(
                Some(hinstance),
                icon_res,
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR,
            )
            .map(|h| HICON(h.0))
            .unwrap_or_default()
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let state_ptr = cs.lpCreateParams as *mut TrayState;
            if !state_ptr.is_null() {
                (*state_ptr).hwnd = hwnd;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
            }
            return LRESULT(0);
        }

        let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayState;
        if !state_ptr.is_null() {
            let state = &mut *state_ptr;
            if msg == state.taskbar_created_msg && state.taskbar_created_msg != 0 {
                let _ = state.add_tray_icon();
                return LRESULT(0);
            }
            match msg {
                WM_TRAYICON => {
                    let mouse_msg = (lparam.0 & 0xFFFF) as u32;
                    match mouse_msg {
                        WM_LBUTTONUP | WM_RBUTTONUP => state.show_context_menu(),
                        WM_MBUTTONUP => state.cycle_device(),
                        _ => {}
                    }
                    return LRESULT(0);
                }
                WM_HOTKEY if wparam.0 as i32 == HOTKEY_CYCLE_ID => {
                    state.cycle_device();
                    return LRESULT(0);
                }
                WM_UPDATE_TOOLTIP => {
                    state.sync_split_roles_if_needed();
                    state.refresh_tooltip();
                    return LRESULT(0);
                }
                WM_SHOW_BALLOON => {
                    let payload_ptr = lparam.0 as *mut BalloonPayload;
                    if !payload_ptr.is_null() {
                        let payload = Box::from_raw(payload_ptr);
                        state.show_balloon(&payload.title, &payload.body);
                    }
                    return LRESULT(0);
                }
                WM_SETTINGCHANGE => {
                    if lparam.0 != 0 {
                        let param = PCWSTR(lparam.0 as *const u16);
                        if String::from_utf16_lossy(param.as_wide()) == "ImmersiveColorSet" {
                            flush_menu_themes();
                        }
                    }
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == TIMER_RETRY_TRAY => {
                    let _ = state.add_tray_icon();
                    return LRESULT(0);
                }
                WM_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    let _ = KillTimer(Some(hwnd), TIMER_RETRY_TRAY);
                    state.unregister_hotkey();
                    state.remove_tray_icon();
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state_ptr));
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                _ => {}
            }
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    pub fn run() -> Result<(), String> {
        let _com = ComGuard::new()?;
        enable_dark_mode_menus();

        // Sync/migrate Scheduled Task autostart and clean up stale %TEMP% installers.
        autostart::sync_on_startup();
        updater::cleanup_temp_installers();

        let audio = match AudioEngine::new() {
            Ok(engine) => Some(engine),
            Err(err) => {
                log_line(&format!("audio: init failed: {err}"));
                None
            }
        };

        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .map_err(|err| format!("GetModuleHandleW: {err}"))?
            .into();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        if unsafe { RegisterClassExW(&wc) } == 0 {
            return Err(format!(
                "RegisterClassExW: {}",
                windows::core::Error::from_thread()
            ));
        }

        let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let icon = load_tray_icon(hinstance);
        if icon.is_invalid() {
            log_line(&format!(
                "tray: LoadImageW icon failed: {}",
                windows::core::Error::from_thread()
            ));
        }

        let state = Box::new(TrayState {
            hwnd: HWND::default(),
            icon,
            taskbar_created_msg,
            tray_added: false,
            add_error_logged: false,
            menu_open: false,
            hotkey_dialog_open: false,
            hotkey_registered: false,
            tooltip: "Windows Audio Switcher".to_string(),
            previous_device_id: None,
            last_known_default_id: None,
            last_auto_sync: None,
            audio,
        });
        let state_raw = Box::into_raw(state);

        // Top-level hidden window (not HWND_MESSAGE) so we receive
        // `TaskbarCreated` and `WM_SETTINGCHANGE` broadcasts.
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                WINDOW_CLASS,
                APP_TITLE,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                Some(state_raw as *const c_void),
            )
        } {
            Ok(hwnd) => hwnd,
            Err(err) => {
                unsafe { drop(Box::from_raw(state_raw)) };
                return Err(format!("CreateWindowExW: {err}"));
            }
        };

        let hwnd_raw = hwnd.0 as usize;

        unsafe {
            let state = &mut *state_raw;

            // Keep tooltip synced with active device on startup and external changes.
            state.refresh_tooltip();
            if let Some(engine) = &mut state.audio {
                if let Err(err) = engine.register_change_callback(move || {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_UPDATE_TOOLTIP,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }) {
                    log_line(&format!("audio: tooltip watcher unavailable: {err}"));
                }
            }

            // Register saved cycle hotkey if configured.
            state.apply_hotkey(settings::cycle_hotkey(), false);

            // Add the tray icon immediately; if Explorer's taskbar isn't ready yet
            // (early Scheduled Task logon), retry every 500ms until it succeeds.
            if !state.add_tray_icon() {
                let _ = SetTimer(Some(hwnd), TIMER_RETRY_TRAY, RETRY_INTERVAL_MS, None);
            }
        }

        updater::spawn_update_check(move || unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        });

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Fallback cleanup if the message loop exited without WM_DESTROY.
        let remaining = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayState;
        if !remaining.is_null() {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(remaining));
            }
        }

        Ok(())
    }
}
