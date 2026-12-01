//! Non-focus-stealing, click-through on-screen switch indicator (OSD) shown
//! briefly when cycling playback devices via global hotkey or middle-click.

#[cfg(target_os = "windows")]
pub use windows_impl::{hide, show_confirmed, show_instant, show_pending};

#[cfg(not(target_os = "windows"))]
pub fn show_instant(_device_name: &str, _index: usize, _total: usize) {}

#[cfg(not(target_os = "windows"))]
pub fn show_pending(
    _device_name: &str,
    _index: usize,
    _total: usize,
    _is_current: bool,
    _delay_ms: u32,
    _notify_hwnd_raw: usize,
    _commit_msg: u32,
) {
}

#[cfg(not(target_os = "windows"))]
pub fn show_confirmed(_device_name: &str, _index: usize, _total: usize) {}

#[cfg(not(target_os = "windows"))]
pub fn hide() {}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmFlush, DWMWA_BORDER_COLOR, DWMWA_CLOAK, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
        DeleteObject, Ellipse, EndPaint, GetDC, GetStockObject, GetTextExtentPoint32W,
        RedrawWindow, ReleaseDC, SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
        DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, NULL_PEN,
        PAINTSTRUCT, RDW_INVALIDATE, RDW_UPDATENOW, SRCCOPY, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, IsWindow, KillTimer,
        PostMessageW, RegisterClassExW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW,
        SetWindowPos, ShowWindow, GWLP_USERDATA, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE,
        SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WM_APP, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WM_TIMER,
        WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };

    use crate::hotkey::{
        accent_colors, client_rect, cursor_monitor_dpi, dispatch_state, draw_text, dwm_set,
        fill_solid, frame_solid, is_dark_mode, scale_px, OwnedFont,
    };

    const OSD_CLASS: PCWSTR = w!("WindowsAudioSwitcherOsdWnd");
    const TIMER_HIDE: usize = 1;
    const TIMER_TICK: usize = 2;
    const WM_OSD_FRAME: u32 = WM_APP + 1;
    const INSTANT_DURATION_MS: u32 = 1500;
    const CONFIRMED_DURATION_MS: u32 = 550;
    const FALLBACK_FRAME_MS: u32 = 16;

    static ACTIVE_OSD: AtomicUsize = AtomicUsize::new(0);

    struct VsyncControl {
        stop: AtomicBool,
        frame_pending: AtomicBool,
    }

    struct VsyncTicker {
        ctrl: Arc<VsyncControl>,
    }

    impl VsyncTicker {
        fn start(hwnd: HWND) -> Option<Self> {
            let ctrl = Arc::new(VsyncControl {
                stop: AtomicBool::new(false),
                frame_pending: AtomicBool::new(false),
            });
            let bg = Arc::clone(&ctrl);
            let hwnd_raw = hwnd.0 as usize;
            std::thread::Builder::new()
                .name("osd-vsync".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    let fallback = Duration::from_millis(FALLBACK_FRAME_MS as u64);
                    let mut fast_flushes = 0u8;
                    while !bg.stop.load(Ordering::Acquire) {
                        let t0 = Instant::now();
                        let err = unsafe { DwmFlush() }.is_err();
                        if err {
                            fast_flushes = 0;
                            std::thread::sleep(fallback);
                        } else if t0.elapsed() < Duration::from_millis(1) {
                            fast_flushes = fast_flushes.saturating_add(1);
                            if fast_flushes >= 2 {
                                std::thread::sleep(fallback);
                            }
                        } else {
                            fast_flushes = 0;
                        }
                        if bg.stop.load(Ordering::Acquire) {
                            break;
                        }
                        if bg
                            .frame_pending
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                        {
                            let ok = unsafe {
                                PostMessageW(
                                    Some(HWND(hwnd_raw as *mut c_void)),
                                    WM_OSD_FRAME,
                                    WPARAM(0),
                                    LPARAM(0),
                                )
                            };
                            if ok.is_err() {
                                break;
                            }
                        }
                    }
                })
                .ok()?;
            Some(Self { ctrl })
        }

        fn ack_frame(&self) {
            self.ctrl.frame_pending.store(false, Ordering::Release);
        }
    }

    impl Drop for VsyncTicker {
        fn drop(&mut self) {
            self.ctrl.stop.store(true, Ordering::Release);
        }
    }

    #[derive(Clone, Copy)]
    enum OsdMode {
        Timed,
        Pending {
            started_at: Instant,
            delay_ms: u32,
            notify_hwnd_raw: usize,
            commit_msg: u32,
            committed: bool,
        },
    }

    struct OsdState {
        text: String,
        index: usize,
        total: usize,
        is_current: bool,
        mode: OsdMode,
        dark_mode: bool,
        accent: COLORREF,
        rounded_dwm: bool,
        dpi: u32,
        font: OwnedFont,
        small_font: OwnedFont,
        vsync: Option<VsyncTicker>,
    }

    struct OsdPalette {
        bg: COLORREF,
        fg: COLORREF,
        muted: COLORREF,
        border: COLORREF,
        dot_inactive: COLORREF,
        track: COLORREF,
    }

    impl OsdPalette {
        const DARK: Self = Self {
            bg: COLORREF(0x0024_2424),
            fg: COLORREF(0x00FF_FFFF),
            muted: COLORREF(0x009E_9E9E),
            border: COLORREF(0x0045_4545),
            dot_inactive: COLORREF(0x005C_5C5C),
            track: COLORREF(0x0034_3434),
        };

        const LIGHT: Self = Self {
            bg: COLORREF(0x00F9_F9F9),
            fg: COLORREF(0x001A_1A1A),
            muted: COLORREF(0x0066_6666),
            border: COLORREF(0x00CC_CCCC),
            dot_inactive: COLORREF(0x00B8_B8B8),
            track: COLORREF(0x00E4_E4E4),
        };

        fn get(dark: bool) -> &'static Self {
            if dark {
                &Self::DARK
            } else {
                &Self::LIGHT
            }
        }
    }

    fn osd_fonts(dpi: u32) -> (OwnedFont, OwnedFont) {
        (
            OwnedFont::new(-15, dpi, FW_SEMIBOLD.0),
            OwnedFont::new(-11, dpi, FW_NORMAL.0),
        )
    }

    fn measure_text_width(text: &str, font: HFONT) -> i32 {
        unsafe {
            let hdc = GetDC(None);
            if hdc.is_invalid() {
                return 180;
            }
            let old = SelectObject(hdc, font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = SIZE::default();
            let ok = GetTextExtentPoint32W(hdc, &wide, &mut size).as_bool();
            SelectObject(hdc, old);
            let _ = ReleaseDC(None, hdc);
            if ok {
                size.cx
            } else {
                180
            }
        }
    }

    fn osd_geometry(text: &str, total: usize, font: HFONT, dpi: u32) -> (i32, i32, i32, i32) {
        let text_w = measure_text_width(text, font);
        let win_w = (text_w + scale_px(44, dpi)).clamp(scale_px(220, dpi), scale_px(440, dpi));
        let win_h = scale_px(if total >= 2 { 58 } else { 42 }, dpi);

        if let Some((_, work)) = crate::tray::cursor_monitor_work_area() {
            let max_x = (work.right - win_w).max(work.left);
            let max_y = (work.bottom - win_h).max(work.top);
            let x = (work.left + (work.right - work.left - win_w) / 2).clamp(work.left, max_x);
            let y = (work.bottom - win_h - scale_px(40, dpi)).clamp(work.top, max_y);
            (x, y, win_w, win_h)
        } else {
            (200, 200, win_w, win_h)
        }
    }

    unsafe fn apply_osd_dwm(hwnd: HWND, dark_mode: bool) -> bool {
        let rounded = dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
        let border_color: u32 = if dark_mode { 0x0045_4545 } else { 0x00CC_CCCC };
        dwm_set(hwnd, DWMWA_BORDER_COLOR, &border_color);
        rounded
    }

    unsafe fn set_osd_schedule(hwnd: HWND, state: &mut OsdState, timed_ms: Option<u32>) {
        match timed_ms {
            Some(ms) => {
                state.vsync = None;
                let _ = KillTimer(Some(hwnd), TIMER_TICK);
                let _ = SetTimer(Some(hwnd), TIMER_HIDE, ms, None);
            }
            None => {
                let _ = KillTimer(Some(hwnd), TIMER_HIDE);
                if state.vsync.is_none() {
                    state.vsync = VsyncTicker::start(hwnd);
                }
                if state.vsync.is_some() {
                    let _ = KillTimer(Some(hwnd), TIMER_TICK);
                } else {
                    let _ = SetTimer(Some(hwnd), TIMER_TICK, FALLBACK_FRAME_MS, None);
                }
            }
        }
    }

    unsafe fn redraw_now(hwnd: HWND) {
        let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
    }

    fn existing_osd_hwnd() -> Option<HWND> {
        let raw = ACTIVE_OSD.load(Ordering::Acquire);
        if raw == 0 {
            return None;
        }
        let hwnd = HWND(raw as *mut c_void);
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            Some(hwnd)
        } else {
            let _ = ACTIVE_OSD.compare_exchange(raw, 0, Ordering::AcqRel, Ordering::Acquire);
            None
        }
    }

    unsafe fn paint_osd(hdc: HDC, rc: RECT, state: &OsdState) {
        let pal = OsdPalette::get(state.dark_mode);
        fill_solid(hdc, rc, pal.bg);

        if !state.rounded_dwm {
            frame_solid(hdc, rc, pal.border);
        }

        let bar_color = if state.is_current {
            pal.muted
        } else {
            state.accent
        };
        let is_pending = matches!(state.mode, OsdMode::Pending { .. });
        let progress_h = if is_pending {
            scale_px(3, state.dpi).max(2)
        } else {
            0
        };

        let text_area_top = if state.total >= 2 {
            scale_px(8, state.dpi)
        } else {
            0
        };
        let text_area_bottom = if state.total >= 2 {
            scale_px(34, state.dpi)
        } else {
            rc.bottom - progress_h
        };

        // Left accent indicator bar.
        let bar_w = scale_px(3, state.dpi).max(2);
        let bar_h = scale_px(16, state.dpi);
        let bar_top = text_area_top + ((text_area_bottom - text_area_top) - bar_h) / 2;
        let bar_left = scale_px(14, state.dpi);
        fill_solid(
            hdc,
            RECT {
                left: bar_left,
                top: bar_top,
                right: bar_left + bar_w,
                bottom: bar_top + bar_h,
            },
            bar_color,
        );

        SetBkMode(hdc, TRANSPARENT);
        let old_font = SelectObject(hdc, state.font.raw().into());
        draw_text(
            hdc,
            state.font.raw(),
            if state.is_current { pal.muted } else { pal.fg },
            RECT {
                left: scale_px(26, state.dpi),
                top: text_area_top,
                right: rc.right - scale_px(14, state.dpi),
                bottom: text_area_bottom,
            },
            &state.text,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        // Pagination dots (or compact counter when > 10 devices).
        if state.total >= 2 {
            if state.total <= 10 {
                let dots_y = scale_px(43, state.dpi);
                let spacing = scale_px(12, state.dpi);
                let active_d = scale_px(6, state.dpi).max(4);
                let inactive_d = scale_px(5, state.dpi).max(3);
                let start_x = rc.right / 2 - ((state.total as i32 - 1) * spacing) / 2;

                let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
                let active_brush = CreateSolidBrush(bar_color);
                let inactive_brush = CreateSolidBrush(pal.dot_inactive);

                for i in 0..state.total {
                    let cx = start_x + (i as i32) * spacing;
                    let is_active = i == state.index;
                    let d = if is_active { active_d } else { inactive_d };
                    let r = d / 2;
                    let old_brush = SelectObject(
                        hdc,
                        if is_active {
                            active_brush.into()
                        } else {
                            inactive_brush.into()
                        },
                    );
                    let _ = Ellipse(hdc, cx - r, dots_y - r, cx - r + d, dots_y - r + d);
                    SelectObject(hdc, old_brush);
                }

                let _ = DeleteObject(active_brush.into());
                let _ = DeleteObject(inactive_brush.into());
                SelectObject(hdc, old_pen);
            } else {
                draw_text(
                    hdc,
                    state.small_font.raw(),
                    pal.muted,
                    RECT {
                        left: 0,
                        top: scale_px(34, state.dpi),
                        right: rc.right,
                        bottom: rc.bottom - progress_h - scale_px(2, state.dpi),
                    },
                    &format!("{} / {}", state.index + 1, state.total),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // Bottom countdown progress bar in Pending mode.
        if let OsdMode::Pending {
            started_at,
            delay_ms,
            ..
        } = state.mode
        {
            fill_solid(
                hdc,
                RECT {
                    left: 0,
                    top: rc.bottom - progress_h,
                    right: rc.right,
                    bottom: rc.bottom,
                },
                pal.track,
            );
            let frac =
                (1.0 - started_at.elapsed().as_secs_f32() * 1000.0 / delay_ms.max(1) as f32)
                    .clamp(0.0, 1.0);
            let fill_w = (rc.right as f32 * frac).round() as i32;
            if fill_w > 0 {
                fill_solid(
                    hdc,
                    RECT {
                        left: 0,
                        top: rc.bottom - progress_h,
                        right: fill_w,
                        bottom: rc.bottom,
                    },
                    bar_color,
                );
            }
        }

        SelectObject(hdc, old_font);
    }

    unsafe fn tick_pending(hwnd: HWND, state: &mut OsdState) {
        if let OsdMode::Pending {
            started_at,
            delay_ms,
            notify_hwnd_raw,
            commit_msg,
            ref mut committed,
        } = state.mode
        {
            if !*committed && started_at.elapsed() >= Duration::from_millis(delay_ms as u64) {
                *committed = true;
                state.vsync = None;
                let _ = KillTimer(Some(hwnd), TIMER_TICK);
                let _ = PostMessageW(
                    Some(HWND(notify_hwnd_raw as *mut c_void)),
                    commit_msg,
                    WPARAM(0),
                    LPARAM(0),
                );
            } else {
                redraw_now(hwnd);
            }
        } else {
            state.vsync = None;
            let _ = KillTimer(Some(hwnd), TIMER_TICK);
        }
    }

    unsafe extern "system" fn osd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        dispatch_state::<OsdState>(hwnd, msg, wparam, lparam, |_| {}, |hwnd, state, msg, wparam, lparam| {
            match msg {
                WM_ERASEBKGND => LRESULT(1),
                WM_TIMER if wparam.0 == TIMER_HIDE => {
                    let _ = KillTimer(Some(hwnd), TIMER_HIDE);
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                WM_OSD_FRAME => {
                    tick_pending(hwnd, state);
                    if let Some(vsync) = &state.vsync {
                        vsync.ack_frame();
                    }
                    LRESULT(0)
                }
                WM_TIMER if wparam.0 == TIMER_TICK => {
                    tick_pending(hwnd, state);
                    LRESULT(0)
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let rc = client_rect(hwnd);

                    if rc.right > 0 && rc.bottom > 0 {
                        let mem_dc = CreateCompatibleDC(Some(hdc));
                        if !mem_dc.is_invalid() {
                            let mem_bm = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
                            if !mem_bm.is_invalid() {
                                let old_bm = SelectObject(mem_dc, mem_bm.into());
                                paint_osd(mem_dc, rc, state);
                                let _ =
                                    BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem_dc), 0, 0, SRCCOPY);
                                SelectObject(mem_dc, old_bm);
                                let _ = DeleteObject(mem_bm.into());
                            } else {
                                paint_osd(hdc, rc, state);
                            }
                            let _ = DeleteDC(mem_dc);
                        } else {
                            paint_osd(hdc, rc, state);
                        }
                    }

                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_DESTROY => {
                    let _ = KillTimer(Some(hwnd), TIMER_HIDE);
                    let _ = KillTimer(Some(hwnd), TIMER_TICK);
                    let _ = ACTIVE_OSD.compare_exchange(
                        hwnd.0 as usize,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state as *mut OsdState));
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        })
    }

    fn show_with_state(
        text: String,
        index: usize,
        total: usize,
        is_current: bool,
        mode: OsdMode,
        timed_ms: Option<u32>,
    ) {
        let dpi = cursor_monitor_dpi();
        let dark_mode = is_dark_mode();
        let accent = accent_colors(dark_mode).text;

        if let Some(existing) = existing_osd_hwnd() {
            let ptr = unsafe { GetWindowLongPtrW(existing, GWLP_USERDATA) } as *mut OsdState;
            if !ptr.is_null() {
                let state = unsafe { &mut *ptr };
                state.text = text;
                state.index = index;
                state.total = total;
                state.is_current = is_current;
                state.mode = mode;
                state.dark_mode = dark_mode;
                state.accent = accent;
                if state.dpi != dpi {
                    state.dpi = dpi;
                    let (font, small_font) = osd_fonts(dpi);
                    state.font = font;
                    state.small_font = small_font;
                }
                let (x, y, win_w, win_h) =
                    osd_geometry(&state.text, state.total, state.font.raw(), dpi);
                unsafe {
                    state.rounded_dwm = apply_osd_dwm(existing, dark_mode);
                    set_osd_schedule(existing, state, timed_ms);
                    let _ = SetWindowPos(
                        existing,
                        Some(HWND_TOPMOST),
                        x,
                        y,
                        win_w,
                        win_h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    redraw_now(existing);
                }
                return;
            }
        }

        let Ok(hmodule) = (unsafe { GetModuleHandleW(None) }) else {
            return;
        };
        let hinstance: HINSTANCE = hmodule.into();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(osd_proc),
            hInstance: hinstance,
            lpszClassName: OSD_CLASS,
            ..Default::default()
        };
        let _ = unsafe { RegisterClassExW(&wc) };

        let (font, small_font) = osd_fonts(dpi);
        let (x, y, win_w, win_h) = osd_geometry(&text, total, font.raw(), dpi);
        let state_raw = Box::into_raw(Box::new(OsdState {
            text,
            index,
            total,
            is_current,
            mode,
            dark_mode,
            accent,
            rounded_dwm: false,
            dpi,
            font,
            small_font,
            vsync: None,
        }));

        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT
                    | WS_EX_LAYERED,
                OSD_CLASS,
                w!(""),
                WS_POPUP,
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
            // Cloak until synchronously painted so DWM never presents a hollow first frame.
            dwm_set(hwnd, DWMWA_CLOAK, &1i32);
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 242, LWA_ALPHA);
            (*state_raw).rounded_dwm = apply_osd_dwm(hwnd, dark_mode);
            ACTIVE_OSD.store(hwnd.0 as usize, Ordering::Release);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            redraw_now(hwnd);
            dwm_set(hwnd, DWMWA_CLOAK, &0i32);
            set_osd_schedule(hwnd, &mut *state_raw, timed_ms);
        }
    }

    fn show_timed(device_name: &str, index: usize, total: usize, duration_ms: u32) {
        show_with_state(
            device_name.to_string(),
            index,
            total,
            false,
            OsdMode::Timed,
            Some(duration_ms),
        );
    }

    /// Show a brief instant-switch notification (used when cycle delay is 0s).
    pub fn show_instant(device_name: &str, index: usize, total: usize) {
        show_timed(device_name, index, total, INSTANT_DURATION_MS);
    }

    /// Show a gated-cycle preview with pagination dots and a draining countdown bar.
    pub fn show_pending(
        device_name: &str,
        index: usize,
        total: usize,
        is_current: bool,
        delay_ms: u32,
        notify_hwnd_raw: usize,
        commit_msg: u32,
    ) {
        let label = if is_current {
            format!("{device_name} (current)")
        } else {
            device_name.to_string()
        };
        show_with_state(
            label,
            index,
            total,
            is_current,
            OsdMode::Pending {
                started_at: Instant::now(),
                delay_ms,
                notify_hwnd_raw,
                commit_msg,
                committed: false,
            },
            None,
        );
    }

    /// Briefly confirm the committed device after a gated-cycle countdown finishes.
    pub fn show_confirmed(device_name: &str, index: usize, total: usize) {
        show_timed(device_name, index, total, CONFIRMED_DURATION_MS);
    }

    /// Dismiss any visible OSD window immediately.
    pub fn hide() {
        if let Some(hwnd) = existing_osd_hwnd() {
            ACTIVE_OSD.store(0, Ordering::Release);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}
