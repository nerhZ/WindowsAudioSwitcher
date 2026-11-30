//! Pure Win32 system-tray window and on-demand context menu.
//!
//! Design highlights:
//! - Single STA main thread handles both Win32 tray messages and Core Audio
//!   (0 background threads at idle, 0 idle CPU wakeups).
//! - Menu is built on demand when clicked and positioned directly inside the
//!   monitor work area via `TrackPopupMenuEx`, eliminating menu flicker,
//!   taskbar overlap, and WinEvent hook hacks.
//! - Handles `TaskbarCreated` and retries `Shell_NotifyIconW(NIM_ADD)` so early
//!   Scheduled Task logon launches before `explorer.exe` finishes always appear.

#[cfg(target_os = "windows")]
pub use windows_impl::run;

#[cfg(not(target_os = "windows"))]
pub fn run() -> Result<(), String> {
    Err("Windows Audio Switcher requires Windows".to_string())
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
        DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics,
        GetWindowLongPtrW, KillTimer, LoadImageW, PostMessageW, PostQuitMessage, RegisterClassExW,
        RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TrackPopupMenuEx,
        TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
        MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SM_CXSMICON,
        SM_CYSMICON, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        TPM_TOPALIGN, WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
        WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    use crate::audio::{AudioEngine, ComGuard};
    use crate::autostart;
    use crate::log::log_line;
    use crate::settings;
    use crate::updater;

    /// Window class name — also used by the NSIS installer to send `WM_CLOSE`
    /// to a running instance before updating.
    const WINDOW_CLASS: PCWSTR = w!("WindowsAudioSwitcherTrayWnd");
    const APP_TITLE: PCWSTR = w!("Windows Audio Switcher");

    const TRAY_ICON_ID: u32 = 1;
    const WM_TRAYICON: u32 = WM_APP + 1;
    const TIMER_RETRY_TRAY: usize = 1;
    const RETRY_INTERVAL_MS: u32 = 500;

    const CMD_AUTOSTART: u32 = 1;
    const CMD_UPDATE_CHECK: u32 = 2;
    const CMD_QUIT: u32 = 3;
    const CMD_DEVICE_BASE: u32 = 100;

    struct TrayState {
        hwnd: HWND,
        icon: HICON,
        taskbar_created_msg: u32,
        tray_added: bool,
        add_error_logged: bool,
        menu_open: bool,
        audio: Option<AudioEngine>,
    }

    impl Drop for TrayState {
        fn drop(&mut self) {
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
            let tip: Vec<u16> = "Windows Audio Switcher".encode_utf16().collect();
            let copy_len = tip.len().min(nid.szTip.len() - 1);
            nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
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

        fn show_context_menu(&mut self) {
            if self.menu_open {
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

            let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else {
                self.menu_open = false;
                return;
            };

            let autostart_flags = MF_STRING
                | if autostart::is_enabled() {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            let update_flags = MF_STRING
                | if settings::update_check_enabled() {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };

            unsafe {
                let _ = AppendMenuW(
                    hmenu,
                    autostart_flags,
                    CMD_AUTOSTART as usize,
                    w!("Start with Windows"),
                );
                let _ = AppendMenuW(
                    hmenu,
                    update_flags,
                    CMD_UPDATE_CHECK as usize,
                    w!("Check for updates on startup"),
                );
                let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

                if devices.is_empty() {
                    let _ = AppendMenuW(
                        hmenu,
                        MF_STRING | MF_GRAYED,
                        0,
                        w!("No playback devices found"),
                    );
                } else {
                    for (idx, device) in devices.iter().enumerate() {
                        // '&' denotes a Win32 menu mnemonic; escape it so device
                        // names render literally.
                        let label: Vec<u16> = device
                            .name
                            .replace('&', "&&")
                            .encode_utf16()
                            .chain(std::iter::once(0))
                            .collect();
                        let flags = MF_STRING
                            | if device.is_default() {
                                MF_CHECKED
                            } else {
                                MF_UNCHECKED
                            };
                        let _ = AppendMenuW(
                            hmenu,
                            flags,
                            (CMD_DEVICE_BASE + idx as u32) as usize,
                            PCWSTR(label.as_ptr()),
                        );
                    }
                }

                let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(hmenu, MF_STRING, CMD_QUIT as usize, w!("Quit"));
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
                CMD_UPDATE_CHECK => {
                    let next = !settings::update_check_enabled();
                    settings::set_update_check_enabled(next);
                    log_line(&format!(
                        "update check on startup: {}",
                        if next { "enabled" } else { "disabled" }
                    ));
                }
                CMD_QUIT => unsafe {
                    let _ = DestroyWindow(self.hwnd);
                },
                id if id >= CMD_DEVICE_BASE => {
                    let idx = (id - CMD_DEVICE_BASE) as usize;
                    if let Some(device) = devices.get(idx) {
                        if let Some(engine) = &self.audio {
                            if let Err(err) = engine.set_default(&device.id) {
                                log_line(&format!(
                                    "audio: switch to '{}' failed: {err}",
                                    device.name
                                ));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Anchor the popup cleanly inside the monitor's work area (screen minus
    /// taskbar) before showing it, so it never overlaps the taskbar or gets
    /// clipped behind a fullscreen window.
    fn clamped_menu_anchor(pt: POINT) -> (i32, i32, windows::Win32::UI::WindowsAndMessaging::TRACK_POPUP_MENU_FLAGS) {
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
            if let Some(proc) = GetProcAddress(uxtheme, windows::core::PCSTR(135 as *const u8)) {
                let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(proc);
                let _ = set_mode(1);
            }
            // Ordinal 136: FlushMenuThemes()
            if let Some(proc) = GetProcAddress(uxtheme, windows::core::PCSTR(136 as *const u8)) {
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
                    if mouse_msg == WM_LBUTTONUP || mouse_msg == WM_RBUTTONUP {
                        state.show_context_menu();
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

        // Sync/migrate Scheduled Task autostart once on launch.
        autostart::sync_on_startup();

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
            audio,
        });
        let state_raw = Box::into_raw(state);

        // Top-level hidden window (not HWND_MESSAGE) so we receive the
        // `TaskbarCreated` broadcast when Explorer starts or restarts.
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

        // Add the tray icon immediately; if Explorer's taskbar isn't ready yet
        // (early Scheduled Task logon), retry every 500ms until it succeeds.
        unsafe {
            let state = &mut *state_raw;
            if !state.add_tray_icon() {
                let _ = SetTimer(Some(hwnd), TIMER_RETRY_TRAY, RETRY_INTERVAL_MS, None);
            }
        }

        let hwnd_raw = hwnd.0 as usize;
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
