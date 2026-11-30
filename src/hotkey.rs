//! Tiny, zero-dependency native Win32 popup window to capture a custom global
//! hotkey combination (e.g. `Ctrl+Alt+A` or `F9`).

use crate::settings::HotkeyConfig;

/// Result of the modal hotkey capture prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureResult {
    /// User pressed a valid hotkey combination.
    Set(HotkeyConfig),
    /// User pressed Backspace or Delete (without modifiers) to clear the hotkey.
    Cleared,
    /// User pressed Escape or closed the dialog.
    Cancelled,
}

#[cfg(target_os = "windows")]
pub use windows_impl::capture_hotkey;

#[cfg(not(target_os = "windows"))]
pub fn capture_hotkey(_current: Option<HotkeyConfig>) -> CaptureResult {
    CaptureResult::Cancelled
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
        GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, SetTextColor,
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER,
        DT_WORDBREAK, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HFONT, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
        VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetCursorPos, GetMessageW, GetWindowLongPtrW, LoadCursorW, RegisterClassExW,
        SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, CREATESTRUCTW,
        GWLP_USERDATA, IDC_ARROW, MSG, SW_SHOW, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_KEYDOWN,
        WM_KEYUP, WM_PAINT, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSEXW, WS_CAPTION, WS_EX_TOPMOST,
        WS_POPUP, WS_SYSMENU,
    };

    use super::CaptureResult;
    use crate::settings::{
        HotkeyConfig, MOD_ALT_BIT, MOD_CTRL_BIT, MOD_SHIFT_BIT, MOD_WIN_BIT,
    };

    const DIALOG_CLASS: PCWSTR = w!("WindowsAudioSwitcherHotkeyWnd");
    const WIN_W: i32 = 360;
    const WIN_H: i32 = 170;

    struct DialogState {
        current_label: String,
        preview: String,
        dark_mode: bool,
        title_font: HFONT,
        body_font: HFONT,
        result: CaptureResult,
        done: AtomicBool,
    }

    impl Drop for DialogState {
        fn drop(&mut self) {
            unsafe {
                if !self.title_font.is_invalid() {
                    let _ = DeleteObject(self.title_font.into());
                }
                if !self.body_font.is_invalid() {
                    let _ = DeleteObject(self.body_font.into());
                }
            }
        }
    }

    fn is_dark_mode() -> bool {
        let mut hkey = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                Some(0),
                KEY_QUERY_VALUE,
                &mut hkey,
            )
        };
        if opened.is_err() {
            return false;
        }
        let mut value = 1u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = unsafe {
            RegQueryValueExW(
                hkey,
                w!("AppsUseLightTheme"),
                None,
                None,
                Some(&mut value as *mut u32 as *mut u8),
                Some(&mut size),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        ok.is_ok() && value == 0
    }

    fn current_modifiers() -> u32 {
        let down = |vk: u16| unsafe { GetKeyState(vk as i32) < 0 };
        let mut mods = 0u32;
        if down(VK_CONTROL.0) || down(VK_LCONTROL.0) || down(VK_RCONTROL.0) {
            mods |= MOD_CTRL_BIT;
        }
        if down(VK_MENU.0) || down(VK_LMENU.0) || down(VK_RMENU.0) {
            mods |= MOD_ALT_BIT;
        }
        if down(VK_SHIFT.0) || down(VK_LSHIFT.0) || down(VK_RSHIFT.0) {
            mods |= MOD_SHIFT_BIT;
        }
        if down(VK_LWIN.0) || down(VK_RWIN.0) {
            mods |= MOD_WIN_BIT;
        }
        mods
    }

    fn is_modifier_vk(vk: u32) -> bool {
        matches!(
            vk as u16,
            x if x == VK_CONTROL.0
                || x == VK_LCONTROL.0
                || x == VK_RCONTROL.0
                || x == VK_MENU.0
                || x == VK_LMENU.0
                || x == VK_RMENU.0
                || x == VK_SHIFT.0
                || x == VK_LSHIFT.0
                || x == VK_RSHIFT.0
                || x == VK_LWIN.0
                || x == VK_RWIN.0
        )
    }

    /// Keys safe to bind even without a modifier (F1–F24, Pause, ScrollLock, media).
    fn allowed_without_modifier(vk: u32) -> bool {
        matches!(vk, 0x70..=0x87 | 0x13 | 0x91 | 0xAD..=0xB3)
    }

    fn modifier_preview(mods: u32) -> String {
        let mut parts = Vec::new();
        if (mods & MOD_CTRL_BIT) != 0 {
            parts.push("Ctrl");
        }
        if (mods & MOD_ALT_BIT) != 0 {
            parts.push("Alt");
        }
        if (mods & MOD_SHIFT_BIT) != 0 {
            parts.push("Shift");
        }
        if (mods & MOD_WIN_BIT) != 0 {
            parts.push("Win");
        }
        if parts.is_empty() {
            "Press a key combination...".to_string()
        } else {
            format!("{} + ...", parts.join("+"))
        }
    }

    unsafe extern "system" fn dlg_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return LRESULT(0);
        }

        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = &mut *ptr;

        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wparam.0 as u32;
                let mods = current_modifiers();

                if vk == VK_ESCAPE.0 as u32 && mods == 0 {
                    state.result = CaptureResult::Cancelled;
                    state.done.store(true, Ordering::Release);
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }

                if (vk == VK_BACK.0 as u32 || vk == VK_DELETE.0 as u32) && mods == 0 {
                    state.result = CaptureResult::Cleared;
                    state.done.store(true, Ordering::Release);
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }

                if is_modifier_vk(vk) {
                    state.preview = modifier_preview(mods);
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    return LRESULT(0);
                }

                if mods == 0 && !allowed_without_modifier(vk) {
                    state.preview = "Include Ctrl, Alt, Shift, Win (or use F1-F24)".to_string();
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    return LRESULT(0);
                }

                state.result = CaptureResult::Set(HotkeyConfig {
                    modifiers: mods,
                    vk,
                });
                state.done.store(true, Ordering::Release);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_KEYUP | WM_SYSKEYUP => {
                state.preview = modifier_preview(current_modifiers());
                let _ = InvalidateRect(Some(hwnd), None, true);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);

                let (bg_color, fg_color, muted_color) = if state.dark_mode {
                    (COLORREF(0x00202020), COLORREF(0x00FFFFFF), COLORREF(0x00A8A8A8))
                } else {
                    (COLORREF(0x00F9F9F9), COLORREF(0x001A1A1A), COLORREF(0x00666666))
                };

                let brush = CreateSolidBrush(bg_color);
                FillRect(hdc, &rc, brush);
                let _ = DeleteObject(brush.into());

                SetBkMode(hdc, TRANSPARENT);

                let old_font = SelectObject(hdc, state.title_font.into());
                SetTextColor(hdc, fg_color);
                let mut r_main = RECT {
                    left: 16,
                    top: 28,
                    right: rc.right - 16,
                    bottom: 78,
                };
                let mut main_w: Vec<u16> = state.preview.encode_utf16().collect();
                DrawTextW(hdc, &mut main_w, &mut r_main, DT_CENTER | DT_WORDBREAK);

                SelectObject(hdc, state.body_font.into());
                SetTextColor(hdc, muted_color);
                let hint = format!(
                    "Current: {}\nBackspace to clear  •  Esc to cancel",
                    state.current_label
                );
                let mut r_hint = RECT {
                    left: 16,
                    top: 84,
                    right: rc.right - 16,
                    bottom: rc.bottom - 12,
                };
                let mut hint_w: Vec<u16> = hint.encode_utf16().collect();
                DrawTextW(hdc, &mut hint_w, &mut r_hint, DT_CENTER | DT_WORDBREAK);

                SelectObject(hdc, old_font);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CLOSE => {
                state.result = CaptureResult::Cancelled;
                state.done.store(true, Ordering::Release);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                state.done.store(true, Ordering::Release);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn make_font(height: i32, weight: u32) -> HFONT {
        unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Segoe UI"),
            )
        }
    }

    /// Open a centered, modal native Win32 prompt to capture a new hotkey.
    pub fn capture_hotkey(current: Option<HotkeyConfig>) -> CaptureResult {
        let Ok(hmodule) = (unsafe { GetModuleHandleW(None) }) else {
            return CaptureResult::Cancelled;
        };
        let hinstance: HINSTANCE = hmodule.into();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dlg_proc),
            hInstance: hinstance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: DIALOG_CLASS,
            ..Default::default()
        };
        // Ignore ERROR_CLASS_ALREADY_EXISTS on subsequent opens.
        let _ = unsafe { RegisterClassExW(&wc) };

        // Center on the monitor containing the cursor.
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let mut mon = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (x, y) = if unsafe { GetMonitorInfoW(hmon, &mut mon) }.as_bool() {
            let w = mon.rcWork;
            (
                w.left + ((w.right - w.left - WIN_W) / 2),
                w.top + ((w.bottom - w.top - WIN_H) / 2),
            )
        } else {
            (200, 200)
        };

        let dark_mode = is_dark_mode();
        let state = Box::new(DialogState {
            current_label: current
                .map(|c| c.display_label())
                .unwrap_or_else(|| "None".to_string()),
            preview: "Press a key combination...".to_string(),
            dark_mode,
            title_font: make_font(-20, FW_SEMIBOLD.0),
            body_font: make_font(-14, FW_NORMAL.0),
            result: CaptureResult::Cancelled,
            done: AtomicBool::new(false),
        });
        let state_raw = Box::into_raw(state);

        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                DIALOG_CLASS,
                w!("Set Cycle Hotkey"),
                WS_POPUP | WS_CAPTION | WS_SYSMENU,
                x,
                y,
                WIN_W,
                WIN_H,
                None,
                None,
                Some(hinstance),
                Some(state_raw as *const c_void),
            )
        }) else {
            unsafe { drop(Box::from_raw(state_raw)) };
            return CaptureResult::Cancelled;
        };

        if dark_mode {
            let enabled: i32 = 1;
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &enabled as *const i32 as *const c_void,
                    std::mem::size_of::<i32>() as u32,
                );
            }
        }

        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }

        let mut msg = MSG::default();
        while !unsafe { (*state_raw).done.load(Ordering::Acquire) } {
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let final_state = unsafe { Box::from_raw(state_raw) };
        final_state.result
    }
}
