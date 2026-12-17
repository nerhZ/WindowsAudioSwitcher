//! Tiny, zero-dependency native Win32 popup dialogs to capture a custom
//! global hotkey, star cycle devices, and configure the gated cycle delay.

use crate::settings::HotkeyConfig;

/// Result of the modal hotkey capture prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureResult {
    /// User pressed a valid hotkey combination.
    Set(HotkeyConfig),
    /// User pressed Backspace or Delete (without modifiers) to clear the hotkey.
    Cleared,
    /// User pressed Escape or closed the dialog.
    Cancelled,
}

#[cfg(target_os = "windows")]
pub use windows_impl::{capture_hotkey, edit_cycle_delay, edit_cycle_devices};
#[cfg(target_os = "windows")]
pub(crate) use windows_impl::{
    accent_colors, adjusted_window_size, centered_origin, client_rect, close_modal,
    cursor_monitor_dpi, dispatch_state, draw_button, draw_text, dwm_set, fill_solid, frame_solid,
    handle_dpi_change, is_dark_mode, lparam_xy, pt_in_rect, run_modal_dialog, scale_px,
    step_row_focus, AccentColors, DialogPalette, OwnedFont,
};

#[cfg(not(target_os = "windows"))]
pub fn capture_hotkey(_current: Option<HotkeyConfig>) -> CaptureResult {
    CaptureResult::Cancelled
}

#[cfg(not(target_os = "windows"))]
pub fn edit_cycle_devices(_devices: Vec<(String, String)>) {}

#[cfg(not(target_os = "windows"))]
pub fn edit_cycle_delay(_current_ms: u32) -> Option<u32> {
    None
}

#[cfg(any(target_os = "windows", test))]
const DEFAULT_ACCENT_ABGR: u32 = 0xFF_D4_78_00;

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedAccent {
    fill: u32,
    hover: u32,
    on_fill: u32,
    text: u32,
    selection_bg: u32,
}

#[cfg(any(target_os = "windows", test))]
fn pack_colorref(r: f32, g: f32, b: f32) -> u32 {
    let clamp = |c: f32| c.round().clamp(0.0, 255.0) as u32;
    (clamp(b) << 16) | (clamp(g) << 8) | clamp(r)
}

#[cfg(any(target_os = "windows", test))]
fn srgb_to_linear(channel_255: f32) -> f32 {
    let c = (channel_255 / 255.0).clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(any(target_os = "windows", test))]
fn relative_luminance(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

#[cfg(any(target_os = "windows", test))]
fn contrast_ratio(l1: f32, l2: f32) -> f32 {
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(any(target_os = "windows", test))]
fn ensure_text_contrast(
    r: f32,
    g: f32,
    b: f32,
    bg_lum: f32,
    lighten: bool,
    min_contrast: f32,
) -> (f32, f32, f32) {
    if contrast_ratio(relative_luminance(r, g, b), bg_lum) >= min_contrast {
        return (r, g, b);
    }
    let target = if lighten { 255.0 } else { 0.0 };
    let blend = |t: f32| {
        (
            r + (target - r) * t,
            g + (target - g) * t,
            b + (target - b) * t,
        )
    };
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    for _ in 0..12 {
        let mid = 0.5 * (lo + hi);
        let (mr, mg, mb) = blend(mid);
        if contrast_ratio(relative_luminance(mr, mg, mb), bg_lum) >= min_contrast {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    blend(hi)
}

#[cfg(any(target_os = "windows", test))]
fn derive_accent_colors(abgr: u32, dark_mode: bool) -> ResolvedAccent {
    let r = (abgr & 0xFF) as f32;
    let g = ((abgr >> 8) & 0xFF) as f32;
    let b = ((abgr >> 16) & 0xFF) as f32;

    let ((ar, ag, ab), (hr, hg, hb)) = if dark_mode {
        let lift = |c: f32, amt: f32| c + (255.0 - c) * amt;
        (
            (lift(r, 0.30), lift(g, 0.30), lift(b, 0.30)),
            (lift(r, 0.22), lift(g, 0.22), lift(b, 0.22)),
        )
    } else {
        ((r, g, b), (r * 0.90, g * 0.90, b * 0.90))
    };

    let on_fill = if relative_luminance(ar, ag, ab) > 0.22 {
        0x0000_0000
    } else {
        0x00FF_FFFF
    };

    let bg_lum = if dark_mode {
        relative_luminance(32.0, 32.0, 32.0)
    } else {
        relative_luminance(249.0, 249.0, 249.0)
    };
    let (tr, tg, tb) = ensure_text_contrast(ar, ag, ab, bg_lum, dark_mode, 4.2);

    let (input_bg, sel_weight) = if dark_mode {
        ((43.0, 43.0, 43.0), 0.30)
    } else {
        ((255.0, 255.0, 255.0), 0.28)
    };
    let mix = |base: f32, top: f32| base + (top - base) * sel_weight;
    let selection_bg = pack_colorref(mix(input_bg.0, tr), mix(input_bg.1, tg), mix(input_bg.2, tb));

    ResolvedAccent {
        fill: pack_colorref(ar, ag, ab),
        hover: pack_colorref(hr, hg, hb),
        on_fill,
        text: pack_colorref(tr, tg, tb),
        selection_bg,
    }
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{
        COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWINDOWATTRIBUTE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect,
        GetStockObject, GetTextExtentPoint32W, InvalidateRect, MonitorFromPoint, SelectObject,
        SetBkMode, SetDCBrushColor, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
        DC_BRUSH, DEFAULT_CHARSET, DEFAULT_PITCH, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS,
        DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FF_DONTCARE,
        FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, MONITOR_DEFAULTTONEAREST,
        OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
        REG_DWORD, REG_VALUE_TYPE,
    };
    use windows::Win32::UI::HiDpi::{
        AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_LCONTROL, VK_LEFT,
        VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU,
        VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_UP,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetCursorPos, GetMessageW, GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage,
        RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, IDC_ARROW, MSG, SWP_NOACTIVATE,
        SWP_NOZORDER, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CHAR, WM_CLOSE, WM_CREATE,
        WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
        WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_EX_TOPMOST, WS_POPUP,
        WS_SYSMENU,
    };

    use super::{derive_accent_colors, CaptureResult, DEFAULT_ACCENT_ABGR};
    use crate::log::log_line;
    use crate::settings::{
        self, modifier_names, HotkeyConfig, MOD_ALT_BIT, MOD_CTRL_BIT, MOD_SHIFT_BIT, MOD_WIN_BIT,
    };

    const DIALOG_CLASS: PCWSTR = w!("WindowsAudioSwitcherHotkeyWnd");
    const CYCLE_CLASS: PCWSTR = w!("WindowsAudioSwitcherCycleWnd");
    const DELAY_CLASS: PCWSTR = w!("WindowsAudioSwitcherDelayWnd");

    const HOTKEY_CLIENT_W: i32 = 390;
    const HOTKEY_CLIENT_H: i32 = 220;

    const CYCLE_CLIENT_W: i32 = 380;
    const CYCLE_PAD: i32 = 12;
    const CYCLE_ROW_H: i32 = 34;
    const CYCLE_FOOTER_H: i32 = 52;

    const DELAY_CLIENT_W: i32 = 340;
    const DELAY_CLIENT_H: i32 = 154;
    const TIMER_CARET: usize = 1;
    const CARET_INTERVAL_MS: u32 = 530;

    pub(crate) struct OwnedFont(HFONT);

    impl OwnedFont {
        pub(crate) fn new(dip: i32, dpi: u32, weight: u32) -> Self {
            let font = unsafe {
                CreateFontW(
                    scale_px(dip, dpi),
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
            };
            Self(font)
        }

        pub(crate) fn raw(&self) -> HFONT {
            self.0
        }
    }

    impl Drop for OwnedFont {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteObject(self.0.into());
                }
            }
        }
    }

    pub(crate) struct DialogPalette {
        pub(crate) bg: COLORREF,
        pub(crate) fg: COLORREF,
        pub(crate) muted: COLORREF,
        pub(crate) hover_bg: COLORREF,
        pub(crate) checkbox_border: COLORREF,
        pub(crate) btn_bg: COLORREF,
        pub(crate) btn_hover: COLORREF,
        pub(crate) cycle_divider: COLORREF,
        pub(crate) delay_divider: COLORREF,
        pub(crate) input_bg: COLORREF,
        pub(crate) err: COLORREF,
    }

    impl DialogPalette {
        const DARK: Self = Self {
            bg: COLORREF(0x0020_2020),
            fg: COLORREF(0x00FF_FFFF),
            muted: COLORREF(0x00A8_A8A8),
            hover_bg: COLORREF(0x002D_2D2D),
            checkbox_border: COLORREF(0x006E_6E6E),
            btn_bg: COLORREF(0x002E_2E2E),
            btn_hover: COLORREF(0x003B_3B3B),
            cycle_divider: COLORREF(0x0033_3333),
            delay_divider: COLORREF(0x003D_3D3D),
            input_bg: COLORREF(0x002B_2B2B),
            err: COLORREF(0x0078_78FF),
        };

        const LIGHT: Self = Self {
            bg: COLORREF(0x00F9_F9F9),
            fg: COLORREF(0x001A_1A1A),
            muted: COLORREF(0x0066_6666),
            hover_bg: COLORREF(0x00E8_E8E8),
            checkbox_border: COLORREF(0x008A_8A8A),
            btn_bg: COLORREF(0x00EB_EBEB),
            btn_hover: COLORREF(0x00DC_DCDC),
            cycle_divider: COLORREF(0x00E0_E0E0),
            delay_divider: COLORREF(0x00D0_D0D0),
            input_bg: COLORREF(0x00FF_FFFF),
            err: COLORREF(0x002B_2BC4),
        };

        pub(crate) fn get(dark: bool) -> &'static Self {
            if dark {
                &Self::DARK
            } else {
                &Self::LIGHT
            }
        }
    }

    fn read_reg_dword(subkey: PCWSTR, value_name: PCWSTR) -> Option<u32> {
        let mut hkey = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey,
                Some(0),
                KEY_QUERY_VALUE,
                &mut hkey,
            )
        };
        if opened.is_err() {
            return None;
        }
        let mut reg_type = REG_VALUE_TYPE::default();
        let mut value = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = unsafe {
            RegQueryValueExW(
                hkey,
                value_name,
                None,
                Some(&mut reg_type),
                Some(&mut value as *mut u32 as *mut u8),
                Some(&mut size),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        (ok.is_ok() && reg_type == REG_DWORD && size == std::mem::size_of::<u32>() as u32)
            .then_some(value)
    }

    pub(crate) fn is_dark_mode() -> bool {
        read_reg_dword(
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
        )
        .is_some_and(|v| v == 0)
    }

    #[derive(Clone, Copy)]
    pub(crate) struct AccentColors {
        pub(crate) fill: COLORREF,
        pub(crate) hover: COLORREF,
        pub(crate) on_fill: COLORREF,
        pub(crate) text: COLORREF,
        pub(crate) selection_bg: COLORREF,
    }

    /// Returns Windows' DWM accent colors (lifted in dark mode for contrast,
    /// falling back to `#0078D4`), plus contrast-safe text and selection shades.
    pub(crate) fn accent_colors(dark_mode: bool) -> AccentColors {
        let abgr = read_reg_dword(w!(r"Software\Microsoft\Windows\DWM"), w!("AccentColor"))
            .or_else(|| {
                read_reg_dword(
                    w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent"),
                    w!("AccentColorMenu"),
                )
            })
            .unwrap_or(DEFAULT_ACCENT_ABGR);
        let c = derive_accent_colors(abgr, dark_mode);
        AccentColors {
            fill: COLORREF(c.fill),
            hover: COLORREF(c.hover),
            on_fill: COLORREF(c.on_fill),
            text: COLORREF(c.text),
            selection_bg: COLORREF(c.selection_bg),
        }
    }

    pub(crate) fn cursor_monitor_dpi() -> u32 {
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let mut dx = 96u32;
        let mut dy = 96u32;
        if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_ok()
            && dx > 0
        {
            dx
        } else {
            96
        }
    }

    pub(crate) fn scale_px(dip: i32, dpi: u32) -> i32 {
        (dip as f32 * dpi as f32 / 96.0).round() as i32
    }

    pub(crate) unsafe fn client_rect(hwnd: HWND) -> RECT {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        rc
    }

    pub(crate) unsafe fn dwm_set<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, val: &T) -> bool {
        DwmSetWindowAttribute(
            hwnd,
            attr,
            val as *const T as *const c_void,
            std::mem::size_of::<T>() as u32,
        )
        .is_ok()
    }

    pub(crate) unsafe fn fill_solid(hdc: HDC, rect: RECT, color: COLORREF) {
        let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
        let _ = SetDCBrushColor(hdc, color);
        FillRect(hdc, &rect, brush);
        SelectObject(hdc, old_brush);
    }

    pub(crate) unsafe fn frame_solid(hdc: HDC, rect: RECT, color: COLORREF) {
        let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
        let _ = SetDCBrushColor(hdc, color);
        FrameRect(hdc, &rect, brush);
        SelectObject(hdc, old_brush);
    }

    pub(crate) unsafe fn draw_text(
        hdc: HDC,
        font: HFONT,
        color: COLORREF,
        mut rect: RECT,
        text: &str,
        flags: DRAW_TEXT_FORMAT,
    ) {
        SelectObject(hdc, font.into());
        SetTextColor(hdc, color);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(hdc, &mut wide, &mut rect, flags);
    }

    pub(crate) unsafe fn draw_button(
        hdc: HDC,
        font: HFONT,
        rect: RECT,
        label: &str,
        bg: Option<COLORREF>,
        border: Option<COLORREF>,
        fg: COLORREF,
    ) {
        if let Some(c) = bg {
            fill_solid(hdc, rect, c);
        }
        if let Some(c) = border {
            frame_solid(hdc, rect, c);
        }
        draw_text(
            hdc,
            font,
            fg,
            rect,
            label,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }

    pub(crate) unsafe fn dispatch_state<S>(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        on_create: impl FnOnce(HWND),
        handler: impl FnOnce(HWND, &mut S, u32, WPARAM, LPARAM) -> LRESULT,
    ) -> LRESULT {
        if msg == WM_CREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            on_create(hwnd);
            return LRESULT(0);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut S;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        handler(hwnd, &mut *ptr, msg, wparam, lparam)
    }

    pub(crate) unsafe fn close_modal(hwnd: HWND, done: &AtomicBool) -> LRESULT {
        done.store(true, Ordering::Release);
        let _ = DestroyWindow(hwnd);
        LRESULT(0)
    }

    pub(crate) unsafe fn handle_dpi_change(
        hwnd: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
        dpi_slot: &mut u32,
        rebuild_fonts: impl FnOnce(u32),
    ) -> LRESULT {
        let new_dpi = (wparam.0 & 0xFFFF) as u32;
        if new_dpi > 0 {
            *dpi_slot = new_dpi;
            rebuild_fonts(new_dpi);
        }
        let suggested = &*(lparam.0 as *const RECT);
        let _ = SetWindowPos(
            hwnd,
            None,
            suggested.left,
            suggested.top,
            suggested.right - suggested.left,
            suggested.bottom - suggested.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(Some(hwnd), None, true);
        LRESULT(0)
    }

    pub(crate) fn adjusted_window_size(
        client_w_dip: i32,
        client_h_dip: i32,
        style: WINDOW_STYLE,
        ex_style: WINDOW_EX_STYLE,
        dpi: u32,
    ) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: scale_px(client_w_dip, dpi),
            bottom: scale_px(client_h_dip, dpi),
        };
        let _ = unsafe { AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi) };
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    pub(crate) fn centered_origin(w: i32, h: i32) -> (i32, i32) {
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

    pub(crate) fn run_modal_dialog<S>(
        class_name: PCWSTR,
        title: PCWSTR,
        proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        client_w_dip: i32,
        client_h_dip: i32,
        init: impl FnOnce(u32, bool, AccentColors) -> S,
        done_flag: impl Fn(&S) -> &AtomicBool,
    ) -> Option<S> {
        let hmodule = unsafe { GetModuleHandleW(None) }.ok()?;
        let hinstance: HINSTANCE = hmodule.into();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: hinstance,
            hIcon: crate::tray::load_app_icon(hinstance, false),
            hIconSm: crate::tray::load_app_icon(hinstance, true),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = unsafe { RegisterClassExW(&wc) };

        let dpi = cursor_monitor_dpi();
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_TOPMOST;
        let (win_w, win_h) = adjusted_window_size(client_w_dip, client_h_dip, style, ex_style, dpi);
        let (x, y) = centered_origin(win_w, win_h);

        let dark_mode = is_dark_mode();
        let accent = accent_colors(dark_mode);
        let state_raw = Box::into_raw(Box::new(init(dpi, dark_mode, accent)));

        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                ex_style,
                class_name,
                title,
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
            return None;
        };

        unsafe {
            if dark_mode {
                let enabled: i32 = 1;
                dwm_set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &enabled);
            }
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);

            let mut msg = MSG::default();
            while !done_flag(&*state_raw).load(Ordering::Acquire) {
                let ret = GetMessageW(&mut msg, None, 0, 0);
                if ret.0 == 0 {
                    PostQuitMessage(msg.wParam.0 as i32);
                    break;
                }
                if ret.0 < 0 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if !done_flag(&*state_raw).load(Ordering::Acquire) {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }

            Some(*Box::from_raw(state_raw))
        }
    }

    pub(crate) fn pt_in_rect(r: RECT, x: i32, y: i32) -> bool {
        x >= r.left && x < r.right && y >= r.top && y < r.bottom
    }

    /// Move a row-focus index with wrapping, staying in `0..len`.
    pub(crate) fn step_row_focus(current: Option<usize>, delta: i32, len: usize) -> Option<usize> {
        if len == 0 {
            return None;
        }
        Some(match current {
            Some(idx) if idx < len => ((idx as i32 + delta).rem_euclid(len as i32)) as usize,
            _ => {
                if delta >= 0 {
                    0
                } else {
                    len - 1
                }
            }
        })
    }

    pub(crate) fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
        let x = (lparam.0 as u32 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
        (x, y)
    }

    // ---- Set Cycle Hotkey dialog ----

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
        settings::modifier_bit_for_vk(vk).is_some()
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

    fn chord_preview(mods: u32, vks: &[u32]) -> String {
        if vks.is_empty() {
            modifier_preview(mods)
        } else {
            HotkeyConfig {
                modifiers: mods,
                vk: vks[0],
                extra_vks: vks[1..].to_vec(),
            }
            .display_label()
        }
    }

    struct DialogState {
        current_label: String,
        preview: String,
        modifiers_active: bool,
        held_vks: Vec<u32>,
        chord_mods: u32,
        chord_vks: Vec<u32>,
        block_hotkey: bool,
        hover_block: bool,
        dark_mode: bool,
        accent: AccentColors,
        dpi: u32,
        title_font: OwnedFont,
        body_font: OwnedFont,
        check_font: OwnedFont,
        small_font: OwnedFont,
        result: CaptureResult,
        done: AtomicBool,
    }

    fn hotkey_checkbox_rect(client_w: i32, dpi: u32) -> RECT {
        let pad_x = scale_px(16, dpi);
        RECT {
            left: pad_x,
            top: scale_px(138, dpi),
            right: client_w - pad_x,
            bottom: scale_px(168, dpi),
        }
    }

    unsafe extern "system" fn dlg_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        dispatch_state::<DialogState>(hwnd, msg, wparam, lparam, |_| {}, |hwnd, state, msg, wparam, lparam| {
            match msg {
                WM_DPICHANGED => handle_dpi_change(hwnd, wparam, lparam, &mut state.dpi, |dpi| {
                    state.title_font = OwnedFont::new(-20, dpi, FW_SEMIBOLD.0);
                    state.body_font = OwnedFont::new(-14, dpi, FW_NORMAL.0);
                    state.check_font = OwnedFont::new(-13, dpi, FW_SEMIBOLD.0);
                    state.small_font = OwnedFont::new(-12, dpi, FW_NORMAL.0);
                }),
                WM_MOUSEMOVE => {
                    let rc = client_rect(hwnd);
                    let (x, y) = lparam_xy(lparam);
                    let hovered = pt_in_rect(hotkey_checkbox_rect(rc.right, state.dpi), x, y);
                    if hovered != state.hover_block {
                        state.hover_block = hovered;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let rc = client_rect(hwnd);
                    let (x, y) = lparam_xy(lparam);
                    if pt_in_rect(hotkey_checkbox_rect(rc.right, state.dpi), x, y) {
                        state.block_hotkey = !state.block_hotkey;
                        settings::set_block_hotkey_enabled(state.block_hotkey);
                        log_line(&format!(
                            "hotkey blocking: {}",
                            if state.block_hotkey {
                                "enabled"
                            } else {
                                "disabled"
                            }
                        ));
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    LRESULT(0)
                }
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    // Ignore auto-repeat while a key is held down.
                    if (lparam.0 & (1 << 30)) != 0 {
                        return LRESULT(0);
                    }
                    let vk = wparam.0 as u32;
                    let mods = current_modifiers();

                    if state.chord_vks.is_empty() && mods == 0 {
                        if vk == VK_ESCAPE.0 as u32 {
                            state.result = CaptureResult::Cancelled;
                            return close_modal(hwnd, &state.done);
                        }
                        if vk == VK_BACK.0 as u32 || vk == VK_DELETE.0 as u32 {
                            state.result = CaptureResult::Cleared;
                            return close_modal(hwnd, &state.done);
                        }
                    }

                    if is_modifier_vk(vk) {
                        state.chord_mods |= mods;
                        state.modifiers_active = mods != 0 || !state.chord_vks.is_empty();
                        state.preview = chord_preview(state.chord_mods, &state.chord_vks);
                    } else {
                        if !state.held_vks.contains(&vk) {
                            state.held_vks.push(vk);
                        }
                        if !state.chord_vks.contains(&vk) {
                            state.chord_vks.push(vk);
                        }
                        state.chord_mods |= mods;
                        state.modifiers_active = true;
                        state.preview = chord_preview(state.chord_mods, &state.chord_vks);
                    }
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    LRESULT(0)
                }
                WM_KEYUP | WM_SYSKEYUP => {
                    let vk = wparam.0 as u32;
                    state.held_vks.retain(|&k| k != vk);
                    let mods = current_modifiers();

                    if mods == 0 && state.held_vks.is_empty() {
                        if !state.chord_vks.is_empty() {
                            let valid = state.chord_mods != 0
                                || (state.chord_vks.len() == 1
                                    && allowed_without_modifier(state.chord_vks[0]));
                            if valid {
                                state.result = CaptureResult::Set(HotkeyConfig {
                                    modifiers: state.chord_mods,
                                    vk: state.chord_vks[0],
                                    extra_vks: state.chord_vks[1..].to_vec(),
                                });
                                return close_modal(hwnd, &state.done);
                            }
                            state.chord_vks.clear();
                            state.chord_mods = 0;
                            state.modifiers_active = false;
                            state.preview =
                                "Include Ctrl, Alt, Shift, Win (or use F1-F24)".to_string();
                        } else {
                            state.chord_mods = 0;
                            state.modifiers_active = false;
                            state.preview = modifier_preview(0);
                        }
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    LRESULT(0)
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let rc = client_rect(hwnd);
                    let pal = DialogPalette::get(state.dark_mode);

                    fill_solid(hdc, rc, pal.bg);
                    SetBkMode(hdc, TRANSPARENT);

                    let pad_x = scale_px(16, state.dpi);
                    let old_font = SelectObject(hdc, state.title_font.raw().into());
                    draw_text(
                        hdc,
                        state.title_font.raw(),
                        if state.modifiers_active {
                            state.accent.text
                        } else {
                            pal.fg
                        },
                        RECT {
                            left: pad_x,
                            top: scale_px(24, state.dpi),
                            right: rc.right - pad_x,
                            bottom: scale_px(72, state.dpi),
                        },
                        &state.preview,
                        DT_CENTER | DT_WORDBREAK,
                    );
                    let hint = format!(
                        "Current: {}\nBackspace to clear  \u{2022}  Esc to cancel",
                        state.current_label
                    );
                    draw_text(
                        hdc,
                        state.body_font.raw(),
                        pal.muted,
                        RECT {
                            left: pad_x,
                            top: scale_px(76, state.dpi),
                            right: rc.right - pad_x,
                            bottom: scale_px(118, state.dpi),
                        },
                        &hint,
                        DT_CENTER | DT_WORDBREAK,
                    );

                    // Divider above the blocking option.
                    let divider_y = scale_px(128, state.dpi);
                    fill_solid(
                        hdc,
                        RECT {
                            left: pad_x,
                            top: divider_y,
                            right: rc.right - pad_x,
                            bottom: divider_y + 1,
                        },
                        pal.cycle_divider,
                    );

                    // Checkbox row.
                    let cb_row = hotkey_checkbox_rect(rc.right, state.dpi);
                    if state.hover_block {
                        fill_solid(hdc, cb_row, pal.hover_bg);
                    }
                    let cb_size = scale_px(16, state.dpi);
                    let cb_left = cb_row.left + scale_px(6, state.dpi);
                    let cb_top = cb_row.top + ((cb_row.bottom - cb_row.top) - cb_size) / 2;
                    let cb_rc = RECT {
                        left: cb_left,
                        top: cb_top,
                        right: cb_left + cb_size,
                        bottom: cb_top + cb_size,
                    };
                    if state.block_hotkey {
                        fill_solid(hdc, cb_rc, state.accent.fill);
                        draw_text(
                            hdc,
                            state.check_font.raw(),
                            state.accent.on_fill,
                            cb_rc,
                            "\u{2713}",
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                    } else {
                        frame_solid(hdc, cb_rc, pal.checkbox_border);
                    }
                    draw_text(
                        hdc,
                        state.body_font.raw(),
                        pal.fg,
                        RECT {
                            left: cb_row.left + scale_px(30, state.dpi),
                            top: cb_row.top,
                            right: cb_row.right - scale_px(6, state.dpi),
                            bottom: cb_row.bottom,
                        },
                        "Block hotkey in other apps & games",
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );

                    // Concise scope/limitation note.
                    draw_text(
                        hdc,
                        state.small_font.raw(),
                        pal.muted,
                        RECT {
                            left: pad_x + scale_px(30, state.dpi),
                            top: scale_px(170, state.dpi),
                            right: rc.right - pad_x,
                            bottom: rc.bottom - scale_px(8, state.dpi),
                        },
                        "Applies to modifier + 1 key (e.g. Alt+`). Multi-key chords & admin games cannot be fully blocked.",
                        DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
                    );

                    SelectObject(hdc, old_font);
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_CLOSE => {
                    state.result = CaptureResult::Cancelled;
                    close_modal(hwnd, &state.done)
                }
                WM_DESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    state.done.store(true, Ordering::Release);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        })
    }

    /// Open a centered, modal native Win32 prompt to capture a new hotkey.
    pub fn capture_hotkey(current: Option<HotkeyConfig>) -> CaptureResult {
        run_modal_dialog(
            DIALOG_CLASS,
            w!("Set Cycle Hotkey"),
            dlg_proc,
            HOTKEY_CLIENT_W,
            HOTKEY_CLIENT_H,
            |dpi, dark_mode, accent| DialogState {
                current_label: current
                    .as_ref()
                    .map(HotkeyConfig::display_label)
                    .unwrap_or_else(|| "None".to_string()),
                preview: "Press a key combination...".to_string(),
                modifiers_active: false,
                held_vks: Vec::new(),
                chord_mods: 0,
                chord_vks: Vec::new(),
                block_hotkey: settings::block_hotkey_enabled(),
                hover_block: false,
                dark_mode,
                accent,
                dpi,
                title_font: OwnedFont::new(-20, dpi, FW_SEMIBOLD.0),
                body_font: OwnedFont::new(-14, dpi, FW_NORMAL.0),
                check_font: OwnedFont::new(-13, dpi, FW_SEMIBOLD.0),
                small_font: OwnedFont::new(-12, dpi, FW_NORMAL.0),
                result: CaptureResult::Cancelled,
                done: AtomicBool::new(false),
            },
            |s| &s.done,
        )
        .map_or(CaptureResult::Cancelled, |s| s.result)
    }

    // ---- Favourite Devices checklist dialog ----

    struct CycleDialogState {
        items: Vec<(String, String, bool)>,
        hover_row: Option<usize>,
        focused_row: Option<usize>,
        focus_visible: bool,
        hover_clear: bool,
        hover_done: bool,
        dark_mode: bool,
        accent: AccentColors,
        dpi: u32,
        body_font: OwnedFont,
        check_font: OwnedFont,
        done: AtomicBool,
    }

    fn cycle_button_rects(client_w: i32, client_h: i32, dpi: u32) -> (RECT, RECT) {
        let pad = scale_px(CYCLE_PAD, dpi);
        let top = client_h - scale_px(CYCLE_FOOTER_H, dpi) + scale_px(10, dpi);
        let bottom = top + scale_px(30, dpi);
        let clear = RECT {
            left: pad,
            top,
            right: pad + scale_px(88, dpi),
            bottom,
        };
        let done = RECT {
            left: client_w - pad - scale_px(76, dpi),
            top,
            right: client_w - pad,
            bottom,
        };
        (clear, done)
    }

    fn hit_test_row(x: i32, y: i32, client_w: i32, item_count: usize, dpi: u32) -> Option<usize> {
        let pad = scale_px(CYCLE_PAD, dpi);
        let row_h = scale_px(CYCLE_ROW_H, dpi).max(1);
        if x < pad || x >= client_w - pad || y < pad {
            return None;
        }
        let idx = ((y - pad) / row_h) as usize;
        (idx < item_count).then_some(idx)
    }

    fn toggle_cycle_row(state: &mut CycleDialogState, idx: usize) {
        let Some((id, name, checked)) = state.items.get_mut(idx) else {
            return;
        };
        let starred = settings::toggle_starred(id);
        *checked = starred;
        log_line(&format!(
            "devices: {} '{name}'",
            if starred { "starred" } else { "unstarred" }
        ));
    }

    unsafe extern "system" fn cycle_dlg_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        dispatch_state::<CycleDialogState>(hwnd, msg, wparam, lparam, |_| {}, |hwnd, state, msg, wparam, lparam| {
            match msg {
                WM_DPICHANGED => handle_dpi_change(hwnd, wparam, lparam, &mut state.dpi, |dpi| {
                    state.body_font = OwnedFont::new(-14, dpi, FW_NORMAL.0);
                    state.check_font = OwnedFont::new(-13, dpi, FW_SEMIBOLD.0);
                }),
                WM_MOUSEMOVE => {
                    let rc = client_rect(hwnd);
                    let (x, y) = lparam_xy(lparam);
                    let any_starred = state.items.iter().any(|it| it.2);
                    let (clear_rc, done_rc) = cycle_button_rects(rc.right, rc.bottom, state.dpi);
                    let new_row = hit_test_row(x, y, rc.right, state.items.len(), state.dpi);
                    let new_clear = any_starred && pt_in_rect(clear_rc, x, y);
                    let new_done = pt_in_rect(done_rc, x, y);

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
                    let rc = client_rect(hwnd);
                    let (x, y) = lparam_xy(lparam);

                    if let Some(idx) = hit_test_row(x, y, rc.right, state.items.len(), state.dpi) {
                        state.focused_row = Some(idx);
                        state.focus_visible = false;
                        toggle_cycle_row(state, idx);
                        let _ = InvalidateRect(Some(hwnd), None, true);
                        return LRESULT(0);
                    }

                    let (clear_rc, done_rc) = cycle_button_rects(rc.right, rc.bottom, state.dpi);
                    if state.items.iter().any(|it| it.2) && pt_in_rect(clear_rc, x, y) {
                        settings::clear_starred();
                        for item in &mut state.items {
                            item.2 = false;
                        }
                        log_line("devices: cleared all starred devices");
                        let _ = InvalidateRect(Some(hwnd), None, true);
                        return LRESULT(0);
                    }

                    if pt_in_rect(done_rc, x, y) {
                        return close_modal(hwnd, &state.done);
                    }
                    LRESULT(0)
                }
                WM_KEYDOWN => {
                    let vk = wparam.0 as u16;
                    let repeat = (lparam.0 & (1 << 30)) != 0;
                    if vk == VK_ESCAPE.0 {
                        if repeat {
                            return LRESULT(0);
                        }
                        return close_modal(hwnd, &state.done);
                    }
                    let back = vk == VK_UP.0 || vk == VK_LEFT.0;
                    let forward = vk == VK_DOWN.0 || vk == VK_RIGHT.0;
                    if back || forward {
                        let delta = if back { -1 } else { 1 };
                        state.focused_row =
                            step_row_focus(state.focused_row, delta, state.items.len());
                        state.focus_visible = true;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                        return LRESULT(0);
                    }
                    if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                        if repeat {
                            return LRESULT(0);
                        }
                        let Some(idx) = state.focused_row.filter(|&i| i < state.items.len())
                        else {
                            return close_modal(hwnd, &state.done);
                        };
                        state.focus_visible = true;
                        toggle_cycle_row(state, idx);
                        let _ = InvalidateRect(Some(hwnd), None, true);
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let rc = client_rect(hwnd);
                    let pal = DialogPalette::get(state.dark_mode);

                    fill_solid(hdc, rc, pal.bg);
                    SetBkMode(hdc, TRANSPARENT);
                    let old_font = SelectObject(hdc, state.body_font.raw().into());

                    let pad = scale_px(CYCLE_PAD, state.dpi);
                    let row_h = scale_px(CYCLE_ROW_H, state.dpi);
                    let footer_h = scale_px(CYCLE_FOOTER_H, state.dpi);
                    let cb_size = scale_px(16, state.dpi);
                    let cb_left_off = scale_px(8, state.dpi);
                    let text_left_off = scale_px(34, state.dpi);
                    let text_right_pad = scale_px(8, state.dpi);

                    if state.items.is_empty() {
                        draw_text(
                            hdc,
                            state.body_font.raw(),
                            pal.muted,
                            RECT {
                                left: pad,
                                top: pad + scale_px(8, state.dpi),
                                right: rc.right - pad,
                                bottom: pad + row_h,
                            },
                            "No visible playback devices",
                            DT_CENTER | DT_WORDBREAK,
                        );
                    } else {
                        for (idx, (_, name, checked)) in state.items.iter().enumerate() {
                            let top = pad + (idx as i32) * row_h;
                            if state.hover_row == Some(idx) {
                                fill_solid(
                                    hdc,
                                    RECT {
                                        left: pad,
                                        top,
                                        right: rc.right - pad,
                                        bottom: top + row_h,
                                    },
                                    pal.hover_bg,
                                );
                            }

                            let cb_top = top + (row_h - cb_size) / 2;
                            let cb_rc = RECT {
                                left: pad + cb_left_off,
                                top: cb_top,
                                right: pad + cb_left_off + cb_size,
                                bottom: cb_top + cb_size,
                            };
                            if *checked {
                                fill_solid(hdc, cb_rc, state.accent.fill);
                                draw_text(
                                    hdc,
                                    state.check_font.raw(),
                                    state.accent.on_fill,
                                    cb_rc,
                                    "\u{2713}",
                                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                                );
                            } else {
                                frame_solid(hdc, cb_rc, pal.checkbox_border);
                            }

                            draw_text(
                                hdc,
                                state.body_font.raw(),
                                pal.fg,
                                RECT {
                                    left: pad + text_left_off,
                                    top,
                                    right: rc.right - pad - text_right_pad,
                                    bottom: top + row_h,
                                },
                                name,
                                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                            );
                            if state.focus_visible && state.focused_row == Some(idx) {
                                frame_solid(
                                    hdc,
                                    RECT {
                                        left: pad,
                                        top,
                                        right: rc.right - pad,
                                        bottom: top + row_h,
                                    },
                                    state.accent.text,
                                );
                            }
                        }
                    }

                    // Footer divider + buttons.
                    let footer_top = rc.bottom - footer_h;
                    fill_solid(
                        hdc,
                        RECT {
                            left: 0,
                            top: footer_top,
                            right: rc.right,
                            bottom: footer_top + 1,
                        },
                        pal.cycle_divider,
                    );

                    let (clear_rc, done_rc) = cycle_button_rects(rc.right, rc.bottom, state.dpi);
                    if state.items.iter().any(|it| it.2) {
                        draw_button(
                            hdc,
                            state.body_font.raw(),
                            clear_rc,
                            "Clear all",
                            state.hover_clear.then_some(pal.hover_bg),
                            None,
                            pal.muted,
                        );
                    }
                    draw_button(
                        hdc,
                        state.body_font.raw(),
                        done_rc,
                        "Done",
                        Some(if state.hover_done {
                            pal.btn_hover
                        } else {
                            pal.btn_bg
                        }),
                        Some(pal.cycle_divider),
                        pal.fg,
                    );

                    SelectObject(hdc, old_font);
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_CLOSE => close_modal(hwnd, &state.done),
                WM_DESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    state.done.store(true, Ordering::Release);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        })
    }

    /// Open a modal native Win32 checklist dialog to star/unstar multiple
    /// favourite (cycle) devices without the menu dismissing after each click.
    pub fn edit_cycle_devices(devices: Vec<(String, String)>) {
        let snap = settings::snapshot();
        let items: Vec<(String, String, bool)> = devices
            .into_iter()
            .map(|(id, name)| {
                let starred = settings::is_starred(&snap, &id);
                (id, name, starred)
            })
            .collect();
        let client_h = CYCLE_PAD + (items.len().max(1) as i32) * CYCLE_ROW_H + CYCLE_FOOTER_H;
        let initial_focus = if items.is_empty() { None } else { Some(0) };

        let _ = run_modal_dialog(
            CYCLE_CLASS,
            w!("Favourite Devices"),
            cycle_dlg_proc,
            CYCLE_CLIENT_W,
            client_h,
            |dpi, dark_mode, accent| CycleDialogState {
                items,
                hover_row: None,
                focused_row: initial_focus,
                focus_visible: false,
                hover_clear: false,
                hover_done: false,
                dark_mode,
                accent,
                dpi,
                body_font: OwnedFont::new(-14, dpi, FW_NORMAL.0),
                check_font: OwnedFont::new(-13, dpi, FW_SEMIBOLD.0),
                done: AtomicBool::new(false),
            },
            |s| &s.done,
        );
    }

    // ---- Set Cycle Delay dialog ----

    struct DelayDialogState {
        input: String,
        selected_all: bool,
        caret_visible: bool,
        error: Option<&'static str>,
        hover_cancel: bool,
        hover_save: bool,
        dark_mode: bool,
        accent: AccentColors,
        dpi: u32,
        value_font: OwnedFont,
        body_font: OwnedFont,
        hint_font: OwnedFont,
        result: Option<u32>,
        done: AtomicBool,
    }

    fn delay_input_rect(client_w: i32, dpi: u32) -> RECT {
        let pad = scale_px(16, dpi);
        RECT {
            left: pad,
            top: scale_px(44, dpi),
            right: client_w - pad,
            bottom: scale_px(80, dpi),
        }
    }

    fn delay_button_rects(client_w: i32, client_h: i32, dpi: u32) -> (RECT, RECT) {
        let pad = scale_px(16, dpi);
        let btn_w = scale_px(76, dpi);
        let btn_h = scale_px(30, dpi);
        let gap = scale_px(8, dpi);
        let bottom = client_h - scale_px(14, dpi);
        let top = bottom - btn_h;
        let save = RECT {
            left: client_w - pad - btn_w,
            top,
            right: client_w - pad,
            bottom,
        };
        let cancel = RECT {
            left: save.left - gap - btn_w,
            top,
            right: save.left - gap,
            bottom,
        };
        (cancel, save)
    }

    unsafe fn try_commit_delay(hwnd: HWND, state: &mut DelayDialogState) {
        if let Some(ms) = settings::parse_delay_ms(&state.input) {
            state.result = Some(ms);
            let _ = close_modal(hwnd, &state.done);
        } else {
            state.error = Some("Enter a number from 0 to 10 seconds");
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }

    unsafe fn reset_caret(hwnd: HWND, state: &mut DelayDialogState) {
        state.caret_visible = true;
        let _ = SetTimer(Some(hwnd), TIMER_CARET, CARET_INTERVAL_MS, None);
    }

    unsafe extern "system" fn delay_dlg_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        dispatch_state::<DelayDialogState>(
            hwnd,
            msg,
            wparam,
            lparam,
            |h| {
                let _ = SetTimer(Some(h), TIMER_CARET, CARET_INTERVAL_MS, None);
            },
            |hwnd, state, msg, wparam, lparam| match msg {
                WM_TIMER if wparam.0 == TIMER_CARET => {
                    state.caret_visible = !state.caret_visible;
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    LRESULT(0)
                }
                WM_DPICHANGED => handle_dpi_change(hwnd, wparam, lparam, &mut state.dpi, |dpi| {
                    state.value_font = OwnedFont::new(-18, dpi, FW_SEMIBOLD.0);
                    state.body_font = OwnedFont::new(-14, dpi, FW_NORMAL.0);
                    state.hint_font = OwnedFont::new(-12, dpi, FW_NORMAL.0);
                }),
                WM_MOUSEMOVE => {
                    let rc = client_rect(hwnd);
                    let (x, y) = lparam_xy(lparam);
                    let (cancel_rc, save_rc) = delay_button_rects(rc.right, rc.bottom, state.dpi);
                    let new_cancel = pt_in_rect(cancel_rc, x, y);
                    let new_save = pt_in_rect(save_rc, x, y);
                    if new_cancel != state.hover_cancel || new_save != state.hover_save {
                        state.hover_cancel = new_cancel;
                        state.hover_save = new_save;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let rc = client_rect(hwnd);
                    let (x, y) = lparam_xy(lparam);
                    let (cancel_rc, save_rc) = delay_button_rects(rc.right, rc.bottom, state.dpi);
                    if pt_in_rect(delay_input_rect(rc.right, state.dpi), x, y) {
                        state.selected_all = false;
                        reset_caret(hwnd, state);
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    } else if pt_in_rect(cancel_rc, x, y) {
                        state.result = None;
                        return close_modal(hwnd, &state.done);
                    } else if pt_in_rect(save_rc, x, y) {
                        try_commit_delay(hwnd, state);
                    }
                    LRESULT(0)
                }
                WM_KEYDOWN => {
                    let vk = wparam.0 as u16;
                    let repeat = (lparam.0 & (1 << 30)) != 0;
                    if vk == VK_ESCAPE.0 {
                        if repeat {
                            return LRESULT(0);
                        }
                        state.result = None;
                        return close_modal(hwnd, &state.done);
                    }
                    if vk == VK_RETURN.0 {
                        if repeat {
                            return LRESULT(0);
                        }
                        try_commit_delay(hwnd, state);
                        return LRESULT(0);
                    }
                    if vk == VK_BACK.0 || vk == VK_DELETE.0 {
                        if state.selected_all {
                            state.input.clear();
                            state.selected_all = false;
                        } else {
                            state.input.pop();
                        }
                        state.error = None;
                        reset_caret(hwnd, state);
                        let _ = InvalidateRect(Some(hwnd), None, true);
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_CHAR => {
                    if let Some(ch) = char::from_u32(wparam.0 as u32) {
                        let dot_allowed =
                            ch != '.' || state.selected_all || !state.input.contains('.');
                        if (ch.is_ascii_digit() || ch == '.') && dot_allowed {
                            if state.selected_all {
                                state.input.clear();
                                state.selected_all = false;
                            }
                            if state.input.len() < 5 {
                                state.input.push(ch);
                                state.error = None;
                                reset_caret(hwnd, state);
                                let _ = InvalidateRect(Some(hwnd), None, true);
                            }
                        }
                    }
                    LRESULT(0)
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let rc = client_rect(hwnd);
                    let pal = DialogPalette::get(state.dark_mode);

                    fill_solid(hdc, rc, pal.bg);
                    SetBkMode(hdc, TRANSPARENT);
                    let old_font = SelectObject(hdc, state.body_font.raw().into());

                    let pad = scale_px(16, state.dpi);
                    draw_text(
                        hdc,
                        state.body_font.raw(),
                        pal.fg,
                        RECT {
                            left: pad,
                            top: scale_px(16, state.dpi),
                            right: rc.right - pad,
                            bottom: scale_px(38, state.dpi),
                        },
                        "Switch delay in seconds (0 = instant):",
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );

                    // Input box.
                    let box_rc = delay_input_rect(rc.right, state.dpi);
                    fill_solid(hdc, box_rc, pal.input_bg);
                    frame_solid(
                        hdc,
                        box_rc,
                        if state.error.is_some() {
                            pal.err
                        } else {
                            state.accent.text
                        },
                    );

                    SelectObject(hdc, state.value_font.raw().into());
                    let text_left = box_rc.left + scale_px(10, state.dpi);
                    let text_right = box_rc.right - scale_px(24, state.dpi);
                    let mut text_w_px = 0i32;
                    let wide_val: Vec<u16> = state.input.encode_utf16().collect();
                    if !wide_val.is_empty() {
                        let mut sz = SIZE::default();
                        if GetTextExtentPoint32W(hdc, &wide_val, &mut sz).as_bool() {
                            text_w_px = sz.cx;
                        }
                    }

                    if state.selected_all && text_w_px > 0 {
                        fill_solid(
                            hdc,
                            RECT {
                                left: text_left - scale_px(2, state.dpi),
                                top: box_rc.top + scale_px(5, state.dpi),
                                right: (text_left + text_w_px + scale_px(2, state.dpi))
                                    .min(text_right),
                                bottom: box_rc.bottom - scale_px(5, state.dpi),
                            },
                            state.accent.selection_bg,
                        );
                    }

                    draw_text(
                        hdc,
                        state.value_font.raw(),
                        pal.fg,
                        RECT {
                            left: text_left,
                            top: box_rc.top,
                            right: text_right,
                            bottom: box_rc.bottom,
                        },
                        &state.input,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );

                    if !state.selected_all && state.caret_visible {
                        let caret_x = (text_left + text_w_px + 1).min(text_right);
                        fill_solid(
                            hdc,
                            RECT {
                                left: caret_x,
                                top: box_rc.top + scale_px(7, state.dpi),
                                right: caret_x + scale_px(2, state.dpi).max(1),
                                bottom: box_rc.bottom - scale_px(7, state.dpi),
                            },
                            pal.fg,
                        );
                    }

                    draw_text(
                        hdc,
                        state.body_font.raw(),
                        pal.muted,
                        RECT {
                            left: box_rc.right - scale_px(26, state.dpi),
                            top: box_rc.top,
                            right: box_rc.right - scale_px(10, state.dpi),
                            bottom: box_rc.bottom,
                        },
                        "s",
                        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
                    );

                    draw_text(
                        hdc,
                        state.hint_font.raw(),
                        if state.error.is_some() {
                            pal.err
                        } else {
                            pal.muted
                        },
                        RECT {
                            left: pad,
                            top: scale_px(86, state.dpi),
                            right: rc.right - pad,
                            bottom: scale_px(106, state.dpi),
                        },
                        state
                            .error
                            .unwrap_or("Enter to save  \u{2022}  Esc to cancel"),
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );

                    let (cancel_rc, save_rc) = delay_button_rects(rc.right, rc.bottom, state.dpi);
                    draw_button(
                        hdc,
                        state.body_font.raw(),
                        cancel_rc,
                        "Cancel",
                        Some(if state.hover_cancel {
                            pal.btn_hover
                        } else {
                            pal.btn_bg
                        }),
                        Some(pal.delay_divider),
                        pal.fg,
                    );
                    draw_button(
                        hdc,
                        state.body_font.raw(),
                        save_rc,
                        "Save",
                        Some(if state.hover_save {
                            state.accent.hover
                        } else {
                            state.accent.fill
                        }),
                        None,
                        state.accent.on_fill,
                    );

                    SelectObject(hdc, old_font);
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_CLOSE => {
                    state.result = None;
                    close_modal(hwnd, &state.done)
                }
                WM_DESTROY => {
                    let _ = KillTimer(Some(hwnd), TIMER_CARET);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    state.done.store(true, Ordering::Release);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            },
        )
    }

    /// Open a centered, modal native Win32 input dialog to configure the gated
    /// cycle delay in seconds (`0` = instant).
    pub fn edit_cycle_delay(current_ms: u32) -> Option<u32> {
        run_modal_dialog(
            DELAY_CLASS,
            w!("Set Cycle Delay"),
            delay_dlg_proc,
            DELAY_CLIENT_W,
            DELAY_CLIENT_H,
            |dpi, dark_mode, accent| DelayDialogState {
                input: settings::format_delay_secs(current_ms),
                selected_all: true,
                caret_visible: true,
                error: None,
                hover_cancel: false,
                hover_save: false,
                dark_mode,
                accent,
                dpi,
                value_font: OwnedFont::new(-18, dpi, FW_SEMIBOLD.0),
                body_font: OwnedFont::new(-14, dpi, FW_NORMAL.0),
                hint_font: OwnedFont::new(-12, dpi, FW_NORMAL.0),
                result: None,
                done: AtomicBool::new(false),
            },
            |s| &s.done,
        )
        .and_then(|s| s.result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn step_row_focus_wraps_and_handles_empty_lists() {
        use super::windows_impl::step_row_focus;

        assert_eq!(step_row_focus(None, 1, 0), None);
        assert_eq!(step_row_focus(None, 1, 3), Some(0));
        assert_eq!(step_row_focus(None, -1, 3), Some(2));
        assert_eq!(step_row_focus(Some(2), 1, 3), Some(0));
        assert_eq!(step_row_focus(Some(0), -1, 3), Some(2));
        assert_eq!(step_row_focus(Some(3), 1, 3), Some(0));
    }

    fn colorref_rgb(color: u32) -> (f32, f32, f32) {
        (
            (color & 0xFF) as f32,
            ((color >> 8) & 0xFF) as f32,
            ((color >> 16) & 0xFF) as f32,
        )
    }

    fn colorref_lum(color: u32) -> f32 {
        let (r, g, b) = colorref_rgb(color);
        relative_luminance(r, g, b)
    }

    #[test]
    fn default_accent_derivation_handles_light_and_dark_modes() {
        let light = derive_accent_colors(DEFAULT_ACCENT_ABGR, false);
        assert_eq!(light.fill, 0x00D4_7800);
        assert_eq!(light.on_fill, 0x00FF_FFFF);
        assert_eq!(light.text, light.fill);
        assert!(colorref_lum(light.hover) < colorref_lum(light.fill));

        let dark = derive_accent_colors(DEFAULT_ACCENT_ABGR, true);
        assert!(colorref_lum(dark.fill) > colorref_lum(light.fill));
        assert!(colorref_lum(dark.hover) < colorref_lum(dark.fill));
        assert_eq!(dark.on_fill, 0x0000_0000);
    }

    #[test]
    fn bright_gold_accent_uses_black_on_fill_and_darkens_light_mode_text() {
        // #FFB900 in DWM ABGR (0xAABBGGRR)
        let gold_abgr = 0xFF00_B9FF;
        let light = derive_accent_colors(gold_abgr, false);
        assert_eq!(light.on_fill, 0x0000_0000);

        let light_bg_lum = relative_luminance(249.0, 249.0, 249.0);
        assert!(contrast_ratio(colorref_lum(light.text), light_bg_lum) >= 4.0);
        assert_ne!(light.text, light.fill);
    }

    #[test]
    fn very_dark_accent_uses_white_on_fill_and_lifts_dark_mode_text() {
        let dark_gray_abgr = 0xFF10_1010;
        let dark = derive_accent_colors(dark_gray_abgr, true);
        assert_eq!(dark.on_fill, 0x00FF_FFFF);

        let dark_bg_lum = relative_luminance(32.0, 32.0, 32.0);
        assert!(contrast_ratio(colorref_lum(dark.text), dark_bg_lum) >= 4.0);
    }

    #[test]
    fn selection_bg_follows_accent_hue_and_preserves_text_contrast() {
        // #E81123 in DWM ABGR (0xAABBGGRR)
        let red_abgr = 0xFF23_11E8;

        let light = derive_accent_colors(red_abgr, false);
        let (lr, _, lb) = colorref_rgb(light.selection_bg);
        assert!(lr > lb);
        let light_fg_lum = relative_luminance(26.0, 26.0, 26.0);
        assert!(contrast_ratio(colorref_lum(light.selection_bg), light_fg_lum) >= 4.5);

        let dark = derive_accent_colors(red_abgr, true);
        let (dr, _, db) = colorref_rgb(dark.selection_bg);
        assert!(dr > db);
        let dark_fg_lum = relative_luminance(255.0, 255.0, 255.0);
        assert!(contrast_ratio(colorref_lum(dark.selection_bg), dark_fg_lum) >= 4.5);
    }

    #[test]
    fn extreme_black_and_white_accents_preserve_contrast_and_colorref_packing() {
        let light_bg_lum = relative_luminance(249.0, 249.0, 249.0);
        let dark_bg_lum = relative_luminance(32.0, 32.0, 32.0);

        for abgr in [0x0000_0000u32, 0xFF00_0000, 0xFFFF_FFFF] {
            for (dark_mode, bg_lum) in [(false, light_bg_lum), (true, dark_bg_lum)] {
                let c = derive_accent_colors(abgr, dark_mode);
                for field in [c.fill, c.hover, c.on_fill, c.text, c.selection_bg] {
                    assert_eq!(field & 0xFF00_0000, 0);
                }
                assert!(contrast_ratio(colorref_lum(c.text), bg_lum) >= 4.0);
                assert!(contrast_ratio(colorref_lum(c.on_fill), colorref_lum(c.fill)) >= 4.0);
                assert!(contrast_ratio(colorref_lum(c.on_fill), colorref_lum(c.hover)) >= 4.0);
            }
        }
    }
}
