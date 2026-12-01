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
pub use windows_impl::{capture_hotkey, edit_cycle_devices};

#[cfg(not(target_os = "windows"))]
pub fn capture_hotkey(_current: Option<HotkeyConfig>) -> CaptureResult {
    CaptureResult::Cancelled
}

#[cfg(not(target_os = "windows"))]
pub fn edit_cycle_devices(_devices: Vec<(String, String)>) {}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
        FrameRect, InvalidateRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY,
        CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
        DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD,
        HDC, HFONT, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
        VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetClientRect, GetMessageW, GetWindowLongPtrW, LoadCursorW, RegisterClassExW,
        SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, CREATESTRUCTW,
        GWLP_USERDATA, IDC_ARROW, MSG, SW_SHOW, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_KEYDOWN,
        WM_KEYUP, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSEXW,
        WS_CAPTION, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU,
    };

    use super::CaptureResult;
    use crate::log::log_line;
    use crate::settings::{
        self, modifier_names, HotkeyConfig, MOD_ALT_BIT, MOD_CTRL_BIT, MOD_SHIFT_BIT, MOD_WIN_BIT,
    };

    const DIALOG_CLASS: PCWSTR = w!("WindowsAudioSwitcherHotkeyWnd");
    const CYCLE_CLASS: PCWSTR = w!("WindowsAudioSwitcherCycleWnd");
    const WIN_W: i32 = 360;
    const WIN_H: i32 = 170;

    const CYCLE_CLIENT_W: i32 = 380;
    const CYCLE_PAD: i32 = 12;
    const CYCLE_ROW_H: i32 = 34;
    const CYCLE_FOOTER_H: i32 = 52;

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

    const MODIFIER_VKS: [(u16, u32); 11] = [
        (VK_CONTROL.0, MOD_CTRL_BIT),
        (VK_LCONTROL.0, MOD_CTRL_BIT),
        (VK_RCONTROL.0, MOD_CTRL_BIT),
        (VK_MENU.0, MOD_ALT_BIT),
        (VK_LMENU.0, MOD_ALT_BIT),
        (VK_RMENU.0, MOD_ALT_BIT),
        (VK_SHIFT.0, MOD_SHIFT_BIT),
        (VK_LSHIFT.0, MOD_SHIFT_BIT),
        (VK_RSHIFT.0, MOD_SHIFT_BIT),
        (VK_LWIN.0, MOD_WIN_BIT),
        (VK_RWIN.0, MOD_WIN_BIT),
    ];

    fn current_modifiers() -> u32 {
        MODIFIER_VKS
            .iter()
            .filter(|(vk, _)| unsafe { GetKeyState(*vk as i32) < 0 })
            .fold(0, |acc, (_, bit)| acc | bit)
    }

    fn is_modifier_vk(vk: u32) -> bool {
        MODIFIER_VKS.iter().any(|(mod_vk, _)| *mod_vk as u32 == vk)
    }

    /// Keys safe to bind even without a modifier (F1-F24, Pause, ScrollLock, media).
    fn allowed_without_modifier(vk: u32) -> bool {
        matches!(vk, 0x70..=0x87 | 0x13 | 0x91 | 0xAD..=0xB3)
    }

    fn modifier_preview(mods: u32) -> String {
        let parts = modifier_names(mods);
        if parts.is_empty() {
            "Press a key combination...".to_string()
        } else {
            format!("{} + ...", parts.join("+"))
        }
    }

    unsafe fn finish(hwnd: HWND, state: &mut DialogState, result: CaptureResult) -> LRESULT {
        state.result = result;
        state.done.store(true, Ordering::Release);
        let _ = DestroyWindow(hwnd);
        LRESULT(0)
    }

    unsafe fn draw_centered(
        hdc: HDC,
        font: HFONT,
        color: COLORREF,
        mut rect: RECT,
        text: &str,
    ) {
        SelectObject(hdc, font.into());
        SetTextColor(hdc, color);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(hdc, &mut wide, &mut rect, DT_CENTER | DT_WORDBREAK);
    }

    unsafe fn fill_solid(hdc: HDC, rect: RECT, color: COLORREF) {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }

    unsafe fn frame_solid(hdc: HDC, rect: RECT, color: COLORREF) {
        let brush = CreateSolidBrush(color);
        FrameRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }

    fn centered_origin(w: i32, h: i32) -> (i32, i32) {
        if let Some((_, mon)) = crate::tray::cursor_monitor_work_area() {
            let x = mon.left + ((mon.right - mon.left - w) / 2);
            let y = mon.top + ((mon.bottom - mon.top - h) / 2);
            (
                x.clamp(mon.left, (mon.right - w).max(mon.left)),
                y.clamp(mon.top, (mon.bottom - h).max(mon.top)),
            )
        } else {
            (200, 200)
        }
    }

    unsafe fn apply_dark_titlebar(hwnd: HWND, dark_mode: bool) {
        if dark_mode {
            let enabled: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &enabled as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }

    unsafe fn run_modal_loop(done: &AtomicBool) {
        let mut msg = MSG::default();
        while !done.load(Ordering::Acquire) {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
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
                    return finish(hwnd, state, CaptureResult::Cancelled);
                }
                if (vk == VK_BACK.0 as u32 || vk == VK_DELETE.0 as u32) && mods == 0 {
                    return finish(hwnd, state, CaptureResult::Cleared);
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
                finish(hwnd, state, CaptureResult::Set(HotkeyConfig { modifiers: mods, vk }))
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

                fill_solid(hdc, rc, bg_color);
                SetBkMode(hdc, TRANSPARENT);

                let old_font = SelectObject(hdc, state.title_font.into());
                draw_centered(
                    hdc,
                    state.title_font,
                    fg_color,
                    RECT { left: 16, top: 28, right: rc.right - 16, bottom: 78 },
                    &state.preview,
                );
                let hint = format!(
                    "Current: {}\nBackspace to clear  •  Esc to cancel",
                    state.current_label
                );
                draw_centered(
                    hdc,
                    state.body_font,
                    muted_color,
                    RECT { left: 16, top: 84, right: rc.right - 16, bottom: rc.bottom - 12 },
                    &hint,
                );

                SelectObject(hdc, old_font);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CLOSE => finish(hwnd, state, CaptureResult::Cancelled),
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
            hIcon: crate::tray::load_app_icon(hinstance, false),
            hIconSm: crate::tray::load_app_icon(hinstance, true),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: DIALOG_CLASS,
            ..Default::default()
        };
        // Ignore ERROR_CLASS_ALREADY_EXISTS on subsequent opens.
        let _ = unsafe { RegisterClassExW(&wc) };

        // Center on the monitor containing the cursor.
        let (x, y) = centered_origin(WIN_W, WIN_H);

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

        unsafe {
            apply_dark_titlebar(hwnd, dark_mode);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            run_modal_loop(&(*state_raw).done);
        }

        let final_state = unsafe { Box::from_raw(state_raw) };
        final_state.result
    }

    struct CycleDialogState {
        items: Vec<(String, String, bool)>,
        hover_row: Option<usize>,
        hover_clear: bool,
        hover_done: bool,
        dark_mode: bool,
        body_font: HFONT,
        check_font: HFONT,
        done: AtomicBool,
    }

    impl Drop for CycleDialogState {
        fn drop(&mut self) {
            unsafe {
                if !self.body_font.is_invalid() {
                    let _ = DeleteObject(self.body_font.into());
                }
                if !self.check_font.is_invalid() {
                    let _ = DeleteObject(self.check_font.into());
                }
            }
        }
    }

    fn pt_in_rect(r: RECT, x: i32, y: i32) -> bool {
        x >= r.left && x < r.right && y >= r.top && y < r.bottom
    }

    fn cycle_footer_top(item_count: usize) -> i32 {
        CYCLE_PAD + (item_count.max(1) as i32) * CYCLE_ROW_H
    }

    fn clear_button_rect(client_h: i32) -> RECT {
        let top = client_h - CYCLE_FOOTER_H + 10;
        RECT {
            left: CYCLE_PAD,
            top,
            right: CYCLE_PAD + 88,
            bottom: top + 30,
        }
    }

    fn done_button_rect(client_w: i32, client_h: i32) -> RECT {
        let top = client_h - CYCLE_FOOTER_H + 10;
        RECT {
            left: client_w - CYCLE_PAD - 76,
            top,
            right: client_w - CYCLE_PAD,
            bottom: top + 30,
        }
    }

    fn hit_test_row(x: i32, y: i32, client_w: i32, item_count: usize) -> Option<usize> {
        if x < CYCLE_PAD || x >= client_w - CYCLE_PAD || y < CYCLE_PAD {
            return None;
        }
        let idx = ((y - CYCLE_PAD) / CYCLE_ROW_H) as usize;
        (idx < item_count).then_some(idx)
    }

    fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
        let x = (lparam.0 as u32 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
        (x, y)
    }

    unsafe extern "system" fn cycle_dlg_proc(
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

        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CycleDialogState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = &mut *ptr;

        match msg {
            WM_MOUSEMOVE => {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let (x, y) = lparam_xy(lparam);
                let any_starred = state.items.iter().any(|it| it.2);
                let new_row = hit_test_row(x, y, rc.right, state.items.len());
                let new_clear = any_starred && pt_in_rect(clear_button_rect(rc.bottom), x, y);
                let new_done = pt_in_rect(done_button_rect(rc.right, rc.bottom), x, y);

                if new_row != state.hover_row
                    || new_clear != state.hover_clear
                    || new_done != state.hover_done
                {
                    state.hover_row = new_row;
                    state.hover_clear = new_clear;
                    state.hover_done = new_done;
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let (x, y) = lparam_xy(lparam);

                if let Some(idx) = hit_test_row(x, y, rc.right, state.items.len()) {
                    let (id, name, checked) = &mut state.items[idx];
                    let starred = settings::toggle_starred(id);
                    *checked = starred;
                    log_line(&format!(
                        "devices: {} '{name}'",
                        if starred { "starred" } else { "unstarred" }
                    ));
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    return LRESULT(0);
                }

                let any_starred = state.items.iter().any(|it| it.2);
                if any_starred && pt_in_rect(clear_button_rect(rc.bottom), x, y) {
                    settings::clear_starred();
                    for item in &mut state.items {
                        item.2 = false;
                    }
                    log_line("devices: cleared all starred devices");
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    return LRESULT(0);
                }

                if pt_in_rect(done_button_rect(rc.right, rc.bottom), x, y) {
                    state.done.store(true, Ordering::Release);
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 || vk == VK_RETURN.0 {
                    state.done.store(true, Ordering::Release);
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);

                let (bg, fg, muted, hover_bg, border, btn_bg, btn_hover) = if state.dark_mode {
                    (
                        COLORREF(0x00202020),
                        COLORREF(0x00FFFFFF),
                        COLORREF(0x00A8A8A8),
                        COLORREF(0x002D2D2D),
                        COLORREF(0x006E6E6E),
                        COLORREF(0x002E2E2E),
                        COLORREF(0x003B3B3B),
                    )
                } else {
                    (
                        COLORREF(0x00F9F9F9),
                        COLORREF(0x001A1A1A),
                        COLORREF(0x00666666),
                        COLORREF(0x00E8E8E8),
                        COLORREF(0x008A8A8A),
                        COLORREF(0x00EBEBEB),
                        COLORREF(0x00DCDCDC),
                    )
                };
                let accent = COLORREF(0x00D47800);
                let divider = if state.dark_mode {
                    COLORREF(0x00333333)
                } else {
                    COLORREF(0x00E0E0E0)
                };

                fill_solid(hdc, rc, bg);
                SetBkMode(hdc, TRANSPARENT);
                let old_font = SelectObject(hdc, state.body_font.into());

                if state.items.is_empty() {
                    draw_centered(
                        hdc,
                        state.body_font,
                        muted,
                        RECT {
                            left: CYCLE_PAD,
                            top: CYCLE_PAD + 8,
                            right: rc.right - CYCLE_PAD,
                            bottom: CYCLE_PAD + CYCLE_ROW_H,
                        },
                        "No visible playback devices",
                    );
                } else {
                    for (idx, (_, name, checked)) in state.items.iter().enumerate() {
                        let top = CYCLE_PAD + (idx as i32) * CYCLE_ROW_H;
                        let row_rc = RECT {
                            left: CYCLE_PAD,
                            top,
                            right: rc.right - CYCLE_PAD,
                            bottom: top + CYCLE_ROW_H,
                        };
                        if state.hover_row == Some(idx) {
                            fill_solid(hdc, row_rc, hover_bg);
                        }

                        let cb_top = top + (CYCLE_ROW_H - 16) / 2;
                        let cb_rc = RECT {
                            left: CYCLE_PAD + 8,
                            top: cb_top,
                            right: CYCLE_PAD + 24,
                            bottom: cb_top + 16,
                        };
                        if *checked {
                            fill_solid(hdc, cb_rc, accent);
                            SelectObject(hdc, state.check_font.into());
                            SetTextColor(hdc, COLORREF(0x00FFFFFF));
                            let mut check_rc = cb_rc;
                            let mut check_w: Vec<u16> = "\u{2713}".encode_utf16().collect();
                            DrawTextW(
                                hdc,
                                &mut check_w,
                                &mut check_rc,
                                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                            );
                        } else {
                            frame_solid(hdc, cb_rc, border);
                        }

                        SelectObject(hdc, state.body_font.into());
                        SetTextColor(hdc, fg);
                        let mut text_rc = RECT {
                            left: CYCLE_PAD + 34,
                            top,
                            right: rc.right - CYCLE_PAD - 8,
                            bottom: top + CYCLE_ROW_H,
                        };
                        let mut label_w: Vec<u16> = name.encode_utf16().collect();
                        DrawTextW(
                            hdc,
                            &mut label_w,
                            &mut text_rc,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                        );
                    }
                }

                // Footer divider + buttons.
                let footer_top = rc.bottom - CYCLE_FOOTER_H;
                fill_solid(
                    hdc,
                    RECT {
                        left: 0,
                        top: footer_top,
                        right: rc.right,
                        bottom: footer_top + 1,
                    },
                    divider,
                );

                SelectObject(hdc, state.body_font.into());
                if state.items.iter().any(|it| it.2) {
                    let mut clear_rc = clear_button_rect(rc.bottom);
                    if state.hover_clear {
                        fill_solid(hdc, clear_rc, hover_bg);
                    }
                    SetTextColor(hdc, muted);
                    let mut clear_w: Vec<u16> = "Clear all".encode_utf16().collect();
                    DrawTextW(
                        hdc,
                        &mut clear_w,
                        &mut clear_rc,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }

                let mut done_rc = done_button_rect(rc.right, rc.bottom);
                fill_solid(hdc, done_rc, if state.hover_done { btn_hover } else { btn_bg });
                frame_solid(hdc, done_rc, divider);
                SetTextColor(hdc, fg);
                let mut done_w: Vec<u16> = "Done".encode_utf16().collect();
                DrawTextW(
                    hdc,
                    &mut done_w,
                    &mut done_rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );

                SelectObject(hdc, old_font);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CLOSE => {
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

    /// Open a modal native Win32 checklist dialog to star/unstar multiple
    /// cycle devices without the menu dismissing after each click.
    pub fn edit_cycle_devices(devices: Vec<(String, String)>) {
        let Ok(hmodule) = (unsafe { GetModuleHandleW(None) }) else {
            return;
        };
        let hinstance: HINSTANCE = hmodule.into();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(cycle_dlg_proc),
            hInstance: hinstance,
            hIcon: crate::tray::load_app_icon(hinstance, false),
            hIconSm: crate::tray::load_app_icon(hinstance, true),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: CYCLE_CLASS,
            ..Default::default()
        };
        let _ = unsafe { RegisterClassExW(&wc) };

        let snap = settings::snapshot();
        let items: Vec<(String, String, bool)> = devices
            .into_iter()
            .map(|(id, name)| {
                let starred = settings::is_starred(&snap, &id);
                (id, name, starred)
            })
            .collect();

        let client_h = cycle_footer_top(items.len()) + CYCLE_FOOTER_H;
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_TOPMOST;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: CYCLE_CLIENT_W,
            bottom: client_h,
        };
        let _ = unsafe { AdjustWindowRectEx(&mut rect, style, false, ex_style) };
        let win_w = rect.right - rect.left;
        let win_h = rect.bottom - rect.top;
        let (x, y) = centered_origin(win_w, win_h);

        let dark_mode = is_dark_mode();
        let state = Box::new(CycleDialogState {
            items,
            hover_row: None,
            hover_clear: false,
            hover_done: false,
            dark_mode,
            body_font: make_font(-14, FW_NORMAL.0),
            check_font: make_font(-13, FW_SEMIBOLD.0),
            done: AtomicBool::new(false),
        });
        let state_raw = Box::into_raw(state);

        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                ex_style,
                CYCLE_CLASS,
                w!("Cycle Devices"),
                style,
                x,
                y,
                win_w,
                win_h,
                None,
                None,
                Some(hinstance),
                Some(state_raw as *const c_void),
            )
        }) else {
            unsafe { drop(Box::from_raw(state_raw)) };
            return;
        };

        unsafe {
            apply_dark_titlebar(hwnd, dark_mode);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            run_modal_loop(&(*state_raw).done);
            drop(Box::from_raw(state_raw));
        }
    }
}
