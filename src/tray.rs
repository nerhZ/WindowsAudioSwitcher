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
#[cfg(target_os = "windows")]
pub(crate) use windows_impl::{cursor_monitor_work_area, load_app_icon};

#[cfg(not(target_os = "windows"))]
pub fn run() -> Result<(), String> {
    Err("Windows Audio Switcher requires Windows".to_string())
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use windows::core::{w, PCSTR, PCWSTR};
    use windows::Win32::Foundation::{
        HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
        VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::Shell::{
        ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO,
        NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CallNextHookEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyMenu, DestroyWindow, DispatchMessageW, EndMenu, GetCursorPos, GetMessageW,
        GetSystemMetrics, GetWindowLongPtrW, IsWindow, KillTimer, LoadImageW, PeekMessageW,
        PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
        SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowsHookExW, TrackPopupMenuEx,
        TranslateMessage, UnhookWindowsHookEx, CREATESTRUCTW, GWLP_USERDATA, HHOOK, HICON, HMENU,
        IMAGE_ICON, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LR_DEFAULTCOLOR, LR_SHARED, MENU_ITEM_FLAGS,
        MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PM_REMOVE,
        SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SW_SHOWNORMAL, TPM_BOTTOMALIGN,
        TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN,
        TRACK_POPUP_MENU_FLAGS, WH_KEYBOARD_LL, WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY,
        WM_HOTKEY, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONUP, WM_MBUTTONUP, WM_NULL, WM_RBUTTONUP,
        WM_SETTINGCHANGE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    use crate::audio::{AudioDevice, AudioEngine, ComGuard};
    use crate::autostart;
    use crate::hotkey::{self, CaptureResult};
    use crate::log::log_line;
    use crate::osd;
    use crate::settings::{self, HotkeyConfig};
    use crate::updater::{self, ManualCheckResult};

    /// Window class name - also used by the NSIS installer to send `WM_CLOSE`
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
    const WM_COMMIT_CYCLE: u32 = WM_APP + 4;
    const WM_CYCLE_CHORD: u32 = WM_APP + 5;
    const WM_DEFERRED_INIT: u32 = WM_APP + 6;

    struct ChordHookState {
        hook_raw: usize,
        hwnd_raw: usize,
        matcher: settings::HotkeyHookState,
    }

    static CHORD_HOOK: Mutex<Option<ChordHookState>> = Mutex::new(None);

    fn live_modifier_bits() -> u32 {
        let mut bits = 0u32;
        let is_down = |vk: i32| unsafe { GetAsyncKeyState(vk) < 0 };
        if is_down(VK_CONTROL.0 as i32) {
            bits |= settings::MOD_CTRL_BIT;
        }
        if is_down(VK_MENU.0 as i32) {
            bits |= settings::MOD_ALT_BIT;
        }
        if is_down(VK_SHIFT.0 as i32) {
            bits |= settings::MOD_SHIFT_BIT;
        }
        if is_down(VK_LWIN.0 as i32) || is_down(VK_RWIN.0 as i32) {
            bits |= settings::MOD_WIN_BIT;
        }
        bits
    }

    unsafe extern "system" fn ll_keyboard_proc(
        n_code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if n_code < 0 {
            return CallNextHookEx(None, n_code, wparam, lparam);
        }
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if (kb.flags.0 & LLKHF_INJECTED.0) != 0 {
            return CallNextHookEx(None, n_code, wparam, lparam);
        }
        let msg = wparam.0 as u32;
        let is_down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let is_up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        if !is_down && !is_up {
            return CallNextHookEx(None, n_code, wparam, lparam);
        }

        let mut swallow = false;
        if let Ok(mut guard) = CHORD_HOOK.try_lock() {
            if let Some(state) = guard.as_mut() {
                let vk = kb.vkCode;
                let ev = if is_up {
                    state.matcher.on_key_up(vk)
                } else {
                    state
                        .matcher
                        .on_key_down_lazy(vk, live_modifier_bits, |k| {
                            GetAsyncKeyState(k as i32) < 0
                        })
                };
                if ev.trigger {
                    post_msg(state.hwnd_raw, WM_CYCLE_CHORD, 0);
                }
                swallow = ev.swallow;
            }
        }

        if swallow {
            LRESULT(1)
        } else {
            CallNextHookEx(None, n_code, wparam, lparam)
        }
    }

    // Menu command IDs (non-overlapping ranges).
    const CMD_AUTOSTART: u32 = 1;
    const CMD_UPDATE_CHECK_STARTUP: u32 = 2;
    const CMD_AUTO_SYNC_ROLES: u32 = 3;
    const CMD_SET_HOTKEY: u32 = 4;
    const CMD_CHECK_UPDATES_NOW: u32 = 5;
    const CMD_EDIT_CYCLE_DEVICES: u32 = 6;
    const CMD_UNHIDE_ALL: u32 = 7;
    const CMD_QUIT: u32 = 8;
    const CMD_AUTO_SYNC_INPUT_ROLES: u32 = 9;
    const CMD_SHOW_SWITCH_OSD: u32 = 10;
    const CMD_OPEN_SOUND_SETTINGS: u32 = 11;
    const CMD_OPEN_VOLUME_MIXER: u32 = 12;
    const CMD_SET_CYCLE_DELAY: u32 = 13;
    const CMD_UNMUTE_ON_SWITCH: u32 = 14;

    const AUTO_SYNC_COOLDOWN: Duration = Duration::from_secs(2);

    const CMD_DEVICE_BASE: u32 = 1_000;
    const CMD_UNHIDE_BASE: u32 = 2_000;

    struct BalloonPayload {
        title: String,
        body: String,
    }

    struct PendingCycle {
        candidates: Vec<(String, String)>,
        index: usize,
        initial_default_id: Option<String>,
        source: &'static str,
    }

    impl PendingCycle {
        fn current(&self) -> Option<(&str, &str, bool)> {
            let (id, name) = self.candidates.get(self.index)?;
            let is_current = self
                .initial_default_id
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(id));
            Some((id, name, is_current))
        }
    }

    struct TrayState {
        hwnd: HWND,
        hinstance: HINSTANCE,
        icon: HICON,
        taskbar_created_msg: u32,
        uxtheme: Option<HMODULE>,
        tray_added: bool,
        add_error_logged: bool,
        menu_open: bool,
        dialog_open: bool,
        closing: bool,
        hotkey_registered: bool,
        /// Cached at startup sync and refreshed on in-app toggles; external
        /// Scheduled Task changes (e.g. Task Scheduler UI) are reflected after
        /// a restart or the next toggle.
        autostart_enabled: bool,
        tooltip: String,
        previous_device_id: Option<String>,
        last_known_default_id: Option<String>,
        last_auto_sync: Option<(String, Instant)>,
        last_auto_sync_input: Option<(String, Instant)>,
        pending_cycle: Option<PendingCycle>,
        audio: Option<AudioEngine>,
    }

    impl Drop for TrayState {
        fn drop(&mut self) {
            self.cancel_pending_cycle();
            self.unregister_hotkey();
            self.remove_tray_icon();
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

        fn record_active_default(&mut self, id: &str) {
            if let Some(prev) = &self.last_known_default_id {
                if !prev.eq_ignore_ascii_case(id) {
                    self.previous_device_id = Some(prev.clone());
                }
            }
            self.last_known_default_id = Some(id.to_string());
        }

        fn refresh_tooltip(&mut self) {
            let active = self
                .audio
                .as_ref()
                .and_then(|engine| engine.default_device_info());

            let next_tip = match active {
                Some((id, name)) => {
                    self.record_active_default(&id);
                    if !name.is_empty() {
                        format!("{name}\nWindows Audio Switcher")
                    } else {
                        "Windows Audio Switcher".to_string()
                    }
                }
                None => "Windows Audio Switcher".to_string(),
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

        /// Run non-critical startup work after the tray icon is already visible:
        /// Task Scheduler reconciliation, temp cleanup, initial audio sync,
        /// notification callback registration, and hotkey registration.
        fn deferred_init(&mut self) {
            self.autostart_enabled = autostart::sync_on_startup();
            updater::cleanup_temp_installers();
            self.sync_all_split_roles();
            self.refresh_tooltip();
            let hwnd_raw = self.hwnd.0 as usize;
            if let Some(engine) = &mut self.audio {
                if let Err(err) = engine.register_change_callback(move || {
                    post_msg(hwnd_raw, WM_UPDATE_TOOLTIP, 0);
                }) {
                    log_line(&format!("audio: tooltip watcher unavailable: {err}"));
                }
            }
            self.apply_hotkey(settings::cycle_hotkey(), false);
        }

        /// Unify split Console/Multimedia/Communications roles for render
        /// (`input = false`) or capture (`input = true`) endpoints.
        fn sync_split_roles(&mut self, input: bool) {
            let enabled = if input {
                settings::auto_sync_input_roles_enabled()
            } else {
                settings::auto_sync_roles_enabled()
            };
            if !enabled {
                return;
            }
            let Some(engine) = &self.audio else {
                return;
            };
            let target = if input {
                engine.split_input_role_target()
            } else {
                engine.split_role_target()
            };
            let Some(target_id) = target else {
                return;
            };
            let cooldown = if input {
                &mut self.last_auto_sync_input
            } else {
                &mut self.last_auto_sync
            };
            if within_cooldown(cooldown, &target_id) {
                return;
            }
            *cooldown = Some((target_id.clone(), Instant::now()));
            let res = if input {
                engine.set_default_input(&target_id)
            } else {
                engine.set_default(&target_id)
            };
            let label = if input { "split input roles" } else { "split roles" };
            match res {
                Ok(_) => {
                    log_line(&format!("audio: auto-synced {label}"));
                    if !input {
                        self.record_active_default(&target_id);
                        self.refresh_tooltip();
                    }
                }
                Err(err) => log_line(&format!("audio: auto-sync {label} failed: {err}")),
            }
        }

        fn sync_all_split_roles(&mut self) {
            self.sync_split_roles(false);
            self.sync_split_roles(true);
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
            let mut guard = CHORD_HOOK.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(state) = guard.take() {
                unsafe {
                    let _ = UnhookWindowsHookEx(HHOOK(state.hook_raw as *mut c_void));
                }
            }
        }

        fn apply_hotkey(&mut self, config: Option<HotkeyConfig>, notify_on_error: bool) {
            if self.closing {
                return;
            }
            self.unregister_hotkey();
            let Some(hk) = config else {
                return;
            };
            if hk.is_chord() || (hk.supports_blocking() && settings::block_hotkey_enabled()) {
                match unsafe {
                    SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(ll_keyboard_proc),
                        Some(self.hinstance),
                        0,
                    )
                } {
                    Ok(hhook) => {
                        let mut guard = CHORD_HOOK.lock().unwrap_or_else(|p| p.into_inner());
                        *guard = Some(ChordHookState {
                            hook_raw: hhook.0 as usize,
                            hwnd_raw: self.hwnd.0 as usize,
                            matcher: settings::HotkeyHookState::new(hk.clone()),
                        });
                        if hk.is_chord() {
                            log_line(&format!("hotkey: registered chord {}", hk.display_label()));
                        } else {
                            log_line(&format!(
                                "hotkey: registered {} (blocking)",
                                hk.display_label()
                            ));
                        }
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
                                    "Could not register {} - keyboard hook failed.",
                                    hk.display_label()
                                ),
                            );
                        }
                    }
                }
                return;
            }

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
                                "Could not register {} - another app may already be using it.",
                                hk.display_label()
                            ),
                        );
                    }
                }
            }
        }

        fn switch_to_device(
            &mut self,
            target_id: &str,
            target_name: &str,
            current_id: Option<&str>,
            source: &str,
        ) -> bool {
            let Some(engine) = &self.audio else {
                return false;
            };
            if let Err(err) = engine.set_default(target_id) {
                log_line(&format!("audio: switch to '{target_name}' failed: {err}"));
                return false;
            }
            log_line(&format!("audio: switched to '{target_name}' ({source})"));
            if settings::unmute_on_switch_enabled() {
                match engine.unmute_device(target_id) {
                    Ok(true) => log_line(&format!("audio: unmuted '{target_name}'")),
                    Ok(false) => {}
                    Err(err) => log_line(&format!("audio: unmute '{target_name}' failed: {err}")),
                }
            }
            if let Some(cur) = current_id {
                self.record_active_default(cur);
            }
            self.record_active_default(target_id);
            self.refresh_tooltip();
            true
        }

        fn cancel_pending_cycle(&mut self) {
            self.pending_cycle = None;
            osd::hide();
        }

        fn build_cycle_candidates(&self, source: &'static str) -> Option<PendingCycle> {
            let devices = self
                .audio
                .as_ref()
                .and_then(|e| e.list_devices().ok())
                .unwrap_or_default();
            if devices.len() < 2 {
                return None;
            }

            let active_ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
            let current_default = current_default_id(&devices);
            let snap = settings::snapshot();
            let ordered_ids = settings::build_cycle_order(
                &active_ids,
                current_default.as_deref(),
                self.previous_device_id.as_deref(),
                &snap,
            );
            let candidates: Vec<(String, String)> = ordered_ids
                .into_iter()
                .filter_map(|id| {
                    devices
                        .iter()
                        .find(|d| d.id.eq_ignore_ascii_case(&id))
                        .map(|d| (d.id.clone(), d.name.clone()))
                })
                .collect();
            if candidates.len() < 2 {
                return None;
            }

            let index = current_default
                .as_deref()
                .and_then(|cur| {
                    candidates
                        .iter()
                        .position(|(id, _)| id.eq_ignore_ascii_case(cur))
                        .map(|pos| (pos + 1) % candidates.len())
                })
                .unwrap_or(0);

            Some(PendingCycle {
                candidates,
                index,
                initial_default_id: current_default,
                source,
            })
        }

        /// Cycle to the next starred device (or toggle last 2 / next visible
        /// device if fewer than 2 active devices are starred). When `cycle_delay_ms > 0`,
        /// previews the selection in the OSD and commits once the countdown expires.
        fn cycle_device(&mut self, source: &'static str) {
            if self.dialog_open {
                return;
            }
            let delay_ms = settings::cycle_delay_ms();
            if delay_ms == 0 {
                self.cancel_pending_cycle();
                let Some(pending) = self.build_cycle_candidates(source) else {
                    return;
                };
                let total = pending.candidates.len();
                let (target_id, target_name) = &pending.candidates[pending.index];
                if self.switch_to_device(
                    target_id,
                    target_name,
                    pending.initial_default_id.as_deref(),
                    source,
                ) && settings::show_switch_osd_enabled()
                {
                    osd::show_instant(target_name, pending.index, total);
                }
                return;
            }

            if let Some(pending) = &mut self.pending_cycle {
                pending.index = (pending.index + 1) % pending.candidates.len();
                pending.source = source;
            } else {
                let Some(pending) = self.build_cycle_candidates(source) else {
                    return;
                };
                self.pending_cycle = Some(pending);
            }

            if let Some(pending) = &self.pending_cycle {
                if let Some((_, target_name, is_current)) = pending.current() {
                    osd::show_pending(
                        target_name,
                        pending.index,
                        pending.candidates.len(),
                        is_current,
                        delay_ms,
                        self.hwnd.0 as usize,
                        WM_COMMIT_CYCLE,
                    );
                }
            }
        }

        fn commit_pending_cycle(&mut self) {
            let Some(pending) = self.pending_cycle.take() else {
                return;
            };
            let Some((target_id, target_name, is_current)) = pending.current() else {
                osd::hide();
                return;
            };
            if is_current {
                osd::hide();
                return;
            }
            if self.switch_to_device(
                target_id,
                target_name,
                pending.initial_default_id.as_deref(),
                pending.source,
            ) && settings::show_switch_osd_enabled()
            {
                osd::show_confirmed(target_name, pending.index, pending.candidates.len());
            } else {
                osd::hide();
            }
        }

        fn run_dialog(&mut self, f: impl FnOnce(&mut Self)) {
            if self.dialog_open || self.closing {
                return;
            }
            self.cancel_pending_cycle();
            self.dialog_open = true;
            f(self);
            self.dialog_open = false;
            if self.closing {
                // The tray window may have been destroyed during the dialog's
                // nested message loop; make sure the outer loop sees WM_QUIT.
                unsafe { PostQuitMessage(0) };
            }
        }

        fn open_hotkey_dialog(&mut self) {
            self.run_dialog(|this| {
                // Temporarily unregister so pressing the existing hotkey doesn't
                // trigger a device cycle while the user is re-binding it.
                let existing = settings::cycle_hotkey();
                this.unregister_hotkey();

                let result = hotkey::capture_hotkey(existing.clone());
                if this.closing {
                    return;
                }
                match result {
                    CaptureResult::Set(hk) => {
                        settings::set_cycle_hotkey(Some(hk.clone()));
                        this.apply_hotkey(Some(hk), true);
                    }
                    CaptureResult::Cleared => {
                        settings::set_cycle_hotkey(None);
                        log_line("hotkey: cleared");
                    }
                    CaptureResult::Cancelled => {
                        this.apply_hotkey(existing, false);
                    }
                }
            });
        }

        fn open_cycle_devices_dialog(&mut self, devices: Vec<(String, String)>) {
            self.run_dialog(|_| hotkey::edit_cycle_devices(devices));
        }

        fn open_cycle_delay_dialog(&mut self) {
            self.run_dialog(|_| {
                if let Some(ms) = hotkey::edit_cycle_delay(settings::cycle_delay_ms()) {
                    settings::set_cycle_delay_ms(ms);
                    log_line(&format!(
                        "cycle delay: set to {}",
                        settings::format_delay_label(ms)
                    ));
                }
            });
        }

        fn show_context_menu(&mut self) {
            if self.menu_open || self.dialog_open {
                unsafe {
                    let _ = SetForegroundWindow(self.hwnd);
                }
                return;
            }
            self.cancel_pending_cycle();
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
            let current_default_id = current_default_id(&devices);
            if let Some(id) = &current_default_id {
                self.record_active_default(id);
            }

            let mut visible_devices: Vec<&AudioDevice> = devices
                .iter()
                .filter(|d| !settings::is_hidden(&snap, &d.id))
                .collect();
            visible_devices.sort_by_key(|d| match settings::star_order(&snap, &d.id) {
                Some(idx) => (0usize, idx),
                None => (1usize, 0usize),
            });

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
                        let label = if settings::is_starred(&snap, &device.id) {
                            format!("\u{2605} {}", device.name)
                        } else {
                            device.name.clone()
                        };
                        append_checked(
                            hmenu,
                            CMD_DEVICE_BASE + idx as u32,
                            &label,
                            device.is_default(),
                        );
                    }
                }

                append_sep(hmenu);

                // 2. Compact Settings submenu.
                if let Ok(settings_menu) = CreatePopupMenu() {
                    append_checked(
                        settings_menu,
                        CMD_AUTOSTART,
                        "Start with Windows",
                        self.autostart_enabled,
                    );
                    append_checked(
                        settings_menu,
                        CMD_UPDATE_CHECK_STARTUP,
                        "Check for updates on startup",
                        snap.update_check_on_startup,
                    );
                    append_checked(
                        settings_menu,
                        CMD_AUTO_SYNC_ROLES,
                        "Auto-sync split roles",
                        snap.auto_sync_roles,
                    );
                    append_checked(
                        settings_menu,
                        CMD_AUTO_SYNC_INPUT_ROLES,
                        "Auto-sync split input roles",
                        snap.auto_sync_input_roles,
                    );
                    append_checked(
                        settings_menu,
                        CMD_SHOW_SWITCH_OSD,
                        "Show switch indicator",
                        snap.show_switch_osd,
                    );
                    append_checked(
                        settings_menu,
                        CMD_UNMUTE_ON_SWITCH,
                        "Unmute output on switch",
                        snap.unmute_on_switch,
                    );

                    append_sep(settings_menu);

                    let hk_label = match snap.cycle_hotkey {
                        Some(hk) => format!("Cycle hotkey: {}", hk.display_label()),
                        None => "Cycle hotkey: None".to_string(),
                    };
                    append_item(settings_menu, CMD_SET_HOTKEY, &hk_label);

                    let star_title = if snap.starred_devices.is_empty() {
                        "Cycle devices".to_string()
                    } else {
                        format!("Cycle devices ({})", snap.starred_devices.len())
                    };
                    append_item(settings_menu, CMD_EDIT_CYCLE_DEVICES, &star_title);

                    let delay_title = format!(
                        "Cycle delay: {}",
                        settings::format_delay_label(snap.cycle_delay_ms)
                    );
                    append_item(settings_menu, CMD_SET_CYCLE_DELAY, &delay_title);

                    // Hidden devices submenu - only shown when >= 1 device is hidden.
                    if !hidden_entries.is_empty() {
                        if let Ok(hidden_menu) = CreatePopupMenu() {
                            for (idx, (_, label)) in hidden_entries.iter().enumerate() {
                                append_item(hidden_menu, CMD_UNHIDE_BASE + idx as u32, label);
                            }
                            append_sep(hidden_menu);
                            append_item(hidden_menu, CMD_UNHIDE_ALL, "Show all hidden devices");
                            append_submenu(
                                settings_menu,
                                hidden_menu,
                                &format!("Hidden devices ({})", hidden_entries.len()),
                            );
                        }
                    }

                    append_sep(settings_menu);
                    append_item(settings_menu, CMD_OPEN_SOUND_SETTINGS, "Sound settings");
                    append_item(settings_menu, CMD_OPEN_VOLUME_MIXER, "Volume mixer");

                    append_sep(settings_menu);
                    append_item(
                        settings_menu,
                        CMD_CHECK_UPDATES_NOW,
                        &format!("Check for updates now (v{})", env!("CARGO_PKG_VERSION")),
                    );

                    append_submenu(hmenu, settings_menu, "Settings");
                }

                // 3. Quit.
                append_item(hmenu, CMD_QUIT, "Quit");
            }

            let (x, y, align_flags) = clamped_menu_anchor();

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
            if self.closing {
                // Window was destroyed while the menu's modal loop was running.
                unsafe { PostQuitMessage(0) };
                return;
            }

            match cmd {
                0 => {}
                CMD_AUTOSTART => {
                    // Query live state on toggle (rare) so external Task Scheduler
                    // changes are corrected instead of acting on the stale cache.
                    let enabled = autostart::is_enabled();
                    self.autostart_enabled = enabled;
                    let res = if enabled {
                        autostart::disable()
                    } else {
                        autostart::enable()
                    };
                    match res {
                        Ok(_) => {
                            self.autostart_enabled = !enabled;
                            log_line(&format!(
                                "autostart: {}",
                                if enabled { "disabled" } else { "enabled" }
                            ));
                        }
                        Err(err) => log_line(&format!(
                            "autostart: {} failed: {err}",
                            if enabled { "disable" } else { "enable" }
                        )),
                    }
                }
                CMD_UPDATE_CHECK_STARTUP => {
                    toggle_setting(
                        "update check on startup",
                        settings::update_check_enabled,
                        settings::set_update_check_enabled,
                    );
                }
                CMD_AUTO_SYNC_ROLES => {
                    if toggle_setting(
                        "auto-sync split roles",
                        settings::auto_sync_roles_enabled,
                        settings::set_auto_sync_roles_enabled,
                    ) {
                        self.sync_split_roles(false);
                    }
                }
                CMD_AUTO_SYNC_INPUT_ROLES => {
                    if toggle_setting(
                        "auto-sync split input roles",
                        settings::auto_sync_input_roles_enabled,
                        settings::set_auto_sync_input_roles_enabled,
                    ) {
                        self.sync_split_roles(true);
                    }
                }
                CMD_SHOW_SWITCH_OSD => {
                    toggle_setting(
                        "switch indicator",
                        settings::show_switch_osd_enabled,
                        settings::set_show_switch_osd_enabled,
                    );
                }
                CMD_UNMUTE_ON_SWITCH => {
                    toggle_setting(
                        "unmute output on switch",
                        settings::unmute_on_switch_enabled,
                        settings::set_unmute_on_switch_enabled,
                    );
                }
                CMD_OPEN_SOUND_SETTINGS => open_uri(w!("ms-settings:sound")),
                CMD_OPEN_VOLUME_MIXER => open_uri(w!("ms-settings:apps-volume")),
                CMD_SET_HOTKEY => {
                    self.open_hotkey_dialog();
                }
                CMD_EDIT_CYCLE_DEVICES => {
                    let list: Vec<(String, String)> = visible_devices
                        .iter()
                        .map(|d| (d.id.clone(), d.name.clone()))
                        .collect();
                    self.open_cycle_devices_dialog(list);
                }
                CMD_SET_CYCLE_DELAY => {
                    self.open_cycle_delay_dialog();
                }
                CMD_UNHIDE_ALL => {
                    settings::unhide_all();
                }
                CMD_CHECK_UPDATES_NOW => {
                    let hwnd_raw = self.hwnd.0 as usize;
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
                                        "Local dev build (v{}) - auto-update skipped.",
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
                            post_msg(hwnd_raw, WM_SHOW_BALLOON, payload as isize);
                        },
                        move || post_msg(hwnd_raw, WM_CLOSE, 0),
                    );
                }
                CMD_QUIT => unsafe {
                    let _ = DestroyWindow(self.hwnd);
                },
                id if (CMD_DEVICE_BASE..CMD_UNHIDE_BASE).contains(&id) => {
                    let idx = (id - CMD_DEVICE_BASE) as usize;
                    if let Some(device) = visible_devices.get(idx) {
                        if shift_held {
                            settings::hide_device(&device.id, &device.name);
                            log_line(&format!("devices: hid '{}'", device.name));
                        } else if ctrl_held {
                            toggle_star_and_log(device);
                        } else {
                            self.switch_to_device(
                                &device.id,
                                &device.name,
                                current_default_id.as_deref(),
                                "menu",
                            );
                        }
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

    fn within_cooldown(last: &Option<(String, Instant)>, target_id: &str) -> bool {
        matches!(
            last,
            Some((last_id, when))
                if last_id.eq_ignore_ascii_case(target_id) && when.elapsed() < AUTO_SYNC_COOLDOWN
        )
    }

    fn open_uri(uri: PCWSTR) {
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                uri,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn post_msg(hwnd_raw: usize, msg: u32, lparam: isize) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut c_void)),
                msg,
                WPARAM(0),
                LPARAM(lparam),
            );
        }
    }

    fn current_default_id(devices: &[AudioDevice]) -> Option<String> {
        devices
            .iter()
            .find(|d| d.is_default() || d.is_default_console)
            .map(|d| d.id.clone())
    }

    fn toggle_setting(label: &str, get: fn() -> bool, set: fn(bool)) -> bool {
        let next = !get();
        set(next);
        log_line(&format!("{label}: {}", if next { "enabled" } else { "disabled" }));
        next
    }

    fn toggle_star_and_log(device: &AudioDevice) {
        let starred = settings::toggle_starred(&device.id);
        log_line(&format!(
            "devices: {} '{}'",
            if starred { "starred" } else { "unstarred" },
            device.name
        ));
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
    unsafe fn append_str(hmenu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str) {
        let wide: Vec<u16> = text
            .replace('&', "&&")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = AppendMenuW(hmenu, flags, id, PCWSTR(wide.as_ptr()));
    }

    unsafe fn append_item(hmenu: HMENU, id: u32, text: &str) {
        append_str(hmenu, MF_STRING, id as usize, text);
    }

    unsafe fn append_checked(hmenu: HMENU, id: u32, text: &str, checked: bool) {
        let flag = if checked { MF_CHECKED } else { MF_UNCHECKED };
        append_str(hmenu, MF_STRING | flag, id as usize, text);
    }

    unsafe fn append_sep(hmenu: HMENU) {
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
    }

    unsafe fn append_submenu(parent: HMENU, submenu: HMENU, title: &str) {
        append_str(parent, MF_POPUP, submenu.0 as usize, title);
    }

    /// Cursor position and the work area of the monitor containing it.
    pub(crate) fn cursor_monitor_work_area() -> Option<(POINT, RECT)> {
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetMonitorInfoW(hmon, &mut info) }
            .as_bool()
            .then_some((pt, info.rcWork))
    }

    /// Anchor the popup cleanly inside the monitor's work area (screen minus
    /// taskbar) before showing it, so it never overlaps the taskbar or gets
    /// clipped behind a fullscreen window.
    fn clamped_menu_anchor() -> (i32, i32, TRACK_POPUP_MENU_FLAGS) {
        let Some((pt, work)) = cursor_monitor_work_area() else {
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            return (pt.x, pt.y, TPM_LEFTALIGN | TPM_BOTTOMALIGN);
        };

        let x = pt.x.clamp(work.left, work.right);
        if pt.y >= work.bottom {
            (x, work.bottom, TPM_LEFTALIGN | TPM_BOTTOMALIGN)
        } else if pt.y <= work.top {
            (x, work.top, TPM_LEFTALIGN | TPM_TOPALIGN)
        } else {
            (x, pt.y, TPM_LEFTALIGN | TPM_BOTTOMALIGN)
        }
    }

    /// Enable (`init = true`) or refresh (`init = false`) native Windows 10/11
    /// Light/Dark menu rendering via `uxtheme.dll` (no-op on older builds).
    fn sync_menu_theme(init: bool, uxtheme: Option<HMODULE>) {
        let Some(uxtheme) = uxtheme else {
            return;
        };
        unsafe {
            if init {
                // Ordinal 135: SetPreferredAppMode(AllowDark = 1)
                if let Some(proc) = GetProcAddress(uxtheme, PCSTR(135 as *const u8)) {
                    let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(proc);
                    let _ = set_mode(1);
                }
            }
            // Ordinal 136: FlushMenuThemes()
            if let Some(proc) = GetProcAddress(uxtheme, PCSTR(136 as *const u8)) {
                let flush: unsafe extern "system" fn() = std::mem::transmute(proc);
                flush();
            }
        }
    }

    pub(crate) fn load_app_icon(hinstance: HINSTANCE, small: bool) -> HICON {
        unsafe {
            let (cx, cy) = if small {
                (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON))
            } else {
                (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON))
            };
            // MAKEINTRESOURCEW(1): integer resource ID 1 embedded by build.rs.
            #[allow(clippy::manual_dangling_ptr)]
            let icon_res = PCWSTR(1usize as *const u16);
            LoadImageW(
                Some(hinstance),
                icon_res,
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR | LR_SHARED,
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
                        WM_MBUTTONUP => state.cycle_device("middle-click"),
                        _ => {}
                    }
                    return LRESULT(0);
                }
                WM_HOTKEY if wparam.0 as i32 == HOTKEY_CYCLE_ID => {
                    state.cycle_device("hotkey");
                    return LRESULT(0);
                }
                WM_CYCLE_CHORD => {
                    state.cycle_device("hotkey hook");
                    return LRESULT(0);
                }
                WM_UPDATE_TOOLTIP => {
                    // One device change fires notifications per role (and our own
                    // switch adds more). Drain all queued duplicates and refresh once.
                    let mut pending = MSG::default();
                    while unsafe {
                        PeekMessageW(
                            &mut pending,
                            Some(hwnd),
                            WM_UPDATE_TOOLTIP,
                            WM_UPDATE_TOOLTIP,
                            PM_REMOVE,
                        )
                    }
                    .as_bool()
                    {}
                    state.sync_all_split_roles();
                    state.refresh_tooltip();
                    return LRESULT(0);
                }
                WM_DEFERRED_INIT => {
                    state.deferred_init();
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
                WM_COMMIT_CYCLE => {
                    state.commit_pending_cycle();
                    return LRESULT(0);
                }
                WM_SETTINGCHANGE => {
                    if lparam.0 != 0 {
                        let param = PCWSTR(lparam.0 as *const u16);
                        if String::from_utf16_lossy(param.as_wide()) == "ImmersiveColorSet" {
                            sync_menu_theme(false, state.uxtheme);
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
                    state.closing = true;
                    let _ = KillTimer(Some(hwnd), TIMER_RETRY_TRAY);
                    let _ = EndMenu();
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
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
        let uxtheme = unsafe { LoadLibraryW(w!("uxtheme.dll")) }.ok();
        sync_menu_theme(true, uxtheme);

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
        let icon = load_app_icon(hinstance, true);
        if icon.is_invalid() {
            log_line(&format!(
                "tray: LoadImageW icon failed: {}",
                windows::core::Error::from_thread()
            ));
        }

        let state = Box::new(TrayState {
            hwnd: HWND::default(),
            hinstance,
            icon,
            taskbar_created_msg,
            uxtheme,
            tray_added: false,
            add_error_logged: false,
            menu_open: false,
            dialog_open: false,
            closing: false,
            hotkey_registered: false,
            autostart_enabled: false,
            tooltip: "Windows Audio Switcher".to_string(),
            previous_device_id: None,
            last_known_default_id: None,
            last_auto_sync: None,
            last_auto_sync_input: None,
            pending_cycle: None,
            audio,
        });
        let state_raw = Box::into_raw(state);

        // Top-level hidden window (not HWND_MESSAGE) so we receive
        // `TaskbarCreated` and `WM_SETTINGCHANGE` broadcasts. WS_EX_TOPMOST
        // keeps the TrackPopupMenuEx popup above the taskbar in z-order if it ever overlaps.
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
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

            // Show the tray icon immediately; if Explorer's taskbar isn't ready yet
            // (early Scheduled Task logon), retry every 500ms until it succeeds.
            if !state.add_tray_icon() {
                let _ = SetTimer(Some(hwnd), TIMER_RETRY_TRAY, RETRY_INTERVAL_MS, None);
            }
        }

        // Defer Task Scheduler reconciliation, temp cleanup, initial audio sync,
        // callback registration, and hotkey setup until after the icon is visible.
        post_msg(hwnd_raw, WM_DEFERRED_INIT, 0);

        updater::spawn_update_check(move || post_msg(hwnd_raw, WM_CLOSE, 0));

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // The window proc no longer frees the state in WM_DESTROY because modal
        // menu/dialog loops can still be using it. Free it exactly once here,
        // after the message loop has fully unwound.
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = DestroyWindow(hwnd);
            }
            drop(Box::from_raw(state_raw));
        }

        Ok(())
    }
}
