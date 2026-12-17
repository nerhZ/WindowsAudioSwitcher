//! Native custom-painted modal Settings window.
//!
//! Reuses the DPI/theme/accent drawing infrastructure from `hotkey.rs` so the
//! settings surface matches the existing hotkey, cycle-devices and cycle-delay
//! dialogs without adding any common-control or XAML dependencies.

/// Initial data passed from the tray when opening the Settings window.
#[derive(Debug, Clone, Default)]
pub struct SettingsInit {
    /// All playback devices as `(id, name)` for the cycle/hide checklists.
    pub devices: Vec<(String, String)>,
    /// Cached "Start with Windows" state.
    pub autostart_enabled: bool,
}

/// Side effects the tray should apply after the Settings window closes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsOutcome {
    pub autostart_enabled: bool,
    pub hotkey_changed: bool,
    pub sync_roles: bool,
    pub sync_input_roles: bool,
    pub open_link: Option<SystemLink>,
    pub check_updates: bool,
}

/// System Settings pages that close the dialog and open `ms-settings:` URIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemLink {
    SoundSettings,
    VolumeMixer,
}

#[cfg(target_os = "windows")]
pub use windows_impl::show_settings;

#[cfg(not(target_os = "windows"))]
pub fn show_settings(init: SettingsInit) -> SettingsOutcome {
    SettingsOutcome {
        autostart_enabled: init.autostart_enabled,
        ..Default::default()
    }
}

#[cfg(any(target_os = "windows", test))]
mod layout {
    pub const CLIENT_W_DIP: i32 = 620;
    pub const CLIENT_H_DIP: i32 = 360;
    const PAD_X_DIP: i32 = 18;
    const PAD_TOP_DIP: i32 = 16;
    const COL_W_DIP: i32 = 278;
    const COL_GAP_DIP: i32 = 28;
    const ROW_H_DIP: i32 = 30;
    const HEADER_H_DIP: i32 = 22;
    const SECTION_GAP_DIP: i32 = 10;
    const FOOTER_H_DIP: i32 = 52;
    const BTN_H_DIP: i32 = 30;
    const BTN_W_DIP: i32 = 76;
    const UPDATES_BTN_W_DIP: i32 = 138;
    const BTN_GAP_DIP: i32 = 8;

    pub const CLIENT_W: i32 = 620;
    pub const CLIENT_H: i32 = 360;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct LayoutRect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    impl LayoutRect {
        pub fn contains(&self, x: i32, y: i32) -> bool {
            x >= self.left && x < self.right && y >= self.top && y < self.bottom
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RowId {
        Autostart,
        UpdateStartup,
        ShowOsd,
        Unmute,
        AutoSyncOut,
        AutoSyncIn,
        Hotkey,
        FavouriteDevices,
        CycleDelay,
        HideDevices,
        SoundSettings,
        VolumeMixer,
    }

    impl RowId {
        pub fn is_toggle(self) -> bool {
            matches!(
                self,
                RowId::Autostart
                    | RowId::UpdateStartup
                    | RowId::ShowOsd
                    | RowId::Unmute
                    | RowId::AutoSyncOut
                    | RowId::AutoSyncIn
            )
        }

        pub fn label(self) -> &'static str {
            match self {
                RowId::Autostart => "Start with Windows",
                RowId::UpdateStartup => "Check for updates on startup",
                RowId::ShowOsd => "Show switch indicator",
                RowId::Unmute => "Unmute output on switch",
                RowId::AutoSyncOut => "Auto-sync split roles",
                RowId::AutoSyncIn => "Auto-sync split input roles",
                RowId::Hotkey => "Cycle hotkey",
                RowId::FavouriteDevices => "Favourite devices",
                RowId::CycleDelay => "Cycle delay",
                RowId::HideDevices => "Hide devices",
                RowId::SoundSettings => "Sound settings",
                RowId::VolumeMixer => "Volume mixer",
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FocusTarget {
        Row(RowId),
        CheckUpdates,
        Close,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct RowBox {
        pub id: RowId,
        pub rect: LayoutRect,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct HeaderBox {
        pub text: &'static str,
        pub rect: LayoutRect,
    }

    #[derive(Debug, Clone)]
    pub struct SettingsLayout {
        #[allow(dead_code)]
        pub client_w: i32,
        #[allow(dead_code)]
        pub client_h: i32,
        pub headers: Vec<HeaderBox>,
        pub rows: Vec<RowBox>,
        pub footer_top: i32,
        pub version: LayoutRect,
        pub updates_button: LayoutRect,
        pub close_button: LayoutRect,
    }

    impl SettingsLayout {
        pub fn row_at(&self, x: i32, y: i32) -> Option<RowId> {
            self.rows
                .iter()
                .find(|row| row.rect.contains(x, y))
                .map(|row| row.id)
        }

        pub fn button_at(&self, x: i32, y: i32) -> Option<FocusTarget> {
            if self.updates_button.contains(x, y) {
                Some(FocusTarget::CheckUpdates)
            } else if self.close_button.contains(x, y) {
                Some(FocusTarget::Close)
            } else {
                None
            }
        }
    }

    fn scale(dip: i32, dpi: u32) -> i32 {
        (dip as f32 * dpi as f32 / 96.0).round() as i32
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32, dpi: u32) -> LayoutRect {
        LayoutRect {
            left: scale(left, dpi),
            top: scale(top, dpi),
            right: scale(right, dpi),
            bottom: scale(bottom, dpi),
        }
    }

    fn push_section(
        rows: &mut Vec<RowBox>,
        headers: &mut Vec<HeaderBox>,
        col_x: i32,
        top: &mut i32,
        title: &'static str,
        ids: &[RowId],
        dpi: u32,
    ) {
        headers.push(HeaderBox {
            text: title,
            rect: rect(
                col_x,
                *top,
                col_x + COL_W_DIP,
                *top + HEADER_H_DIP,
                dpi,
            ),
        });
        *top += HEADER_H_DIP;
        for &id in ids {
            rows.push(RowBox {
                id,
                rect: rect(
                    col_x,
                    *top,
                    col_x + COL_W_DIP,
                    *top + ROW_H_DIP,
                    dpi,
                ),
            });
            *top += ROW_H_DIP;
        }
        *top += SECTION_GAP_DIP;
    }

    pub fn settings_layout(dpi: u32) -> SettingsLayout {
        let client_w = scale(CLIENT_W_DIP, dpi);
        let client_h = scale(CLIENT_H_DIP, dpi);
        let left_x = PAD_X_DIP;
        let right_x = PAD_X_DIP + COL_W_DIP + COL_GAP_DIP;

        let mut headers = Vec::new();
        let mut rows = Vec::new();

        let mut left_top = PAD_TOP_DIP;
        push_section(
            &mut rows,
            &mut headers,
            left_x,
            &mut left_top,
            "STARTUP & UPDATES",
            &[RowId::Autostart, RowId::UpdateStartup],
            dpi,
        );
        push_section(
            &mut rows,
            &mut headers,
            left_x,
            &mut left_top,
            "SWITCHING",
            &[RowId::ShowOsd, RowId::Unmute],
            dpi,
        );
        push_section(
            &mut rows,
            &mut headers,
            left_x,
            &mut left_top,
            "AUDIO ROLES",
            &[RowId::AutoSyncOut, RowId::AutoSyncIn],
            dpi,
        );

        let mut right_top = PAD_TOP_DIP;
        push_section(
            &mut rows,
            &mut headers,
            right_x,
            &mut right_top,
            "CYCLE",
            &[
                RowId::Hotkey,
                RowId::FavouriteDevices,
                RowId::CycleDelay,
                RowId::HideDevices,
            ],
            dpi,
        );
        push_section(
            &mut rows,
            &mut headers,
            right_x,
            &mut right_top,
            "SYSTEM",
            &[RowId::SoundSettings, RowId::VolumeMixer],
            dpi,
        );

        let footer_top_dip = CLIENT_H_DIP - FOOTER_H_DIP;
        let btn_top_dip = footer_top_dip + (FOOTER_H_DIP - BTN_H_DIP) / 2;
        let close_right_dip = CLIENT_W_DIP - PAD_X_DIP;
        let close_left_dip = close_right_dip - BTN_W_DIP;
        let updates_right_dip = close_left_dip - BTN_GAP_DIP;
        let updates_left_dip = updates_right_dip - UPDATES_BTN_W_DIP;

        let footer_top = scale(footer_top_dip, dpi);
        let version = rect(
            PAD_X_DIP,
            footer_top_dip,
            updates_left_dip - BTN_GAP_DIP,
            CLIENT_H_DIP,
            dpi,
        );
        let updates_button = rect(
            updates_left_dip,
            btn_top_dip,
            updates_right_dip,
            btn_top_dip + BTN_H_DIP,
            dpi,
        );
        let close_button = rect(
            close_left_dip,
            btn_top_dip,
            close_right_dip,
            btn_top_dip + BTN_H_DIP,
            dpi,
        );

        SettingsLayout {
            client_w,
            client_h,
            headers,
            rows,
            footer_top,
            version,
            updates_button,
            close_button,
        }
    }

    pub fn focus_order() -> Vec<FocusTarget> {
        vec![
            FocusTarget::Row(RowId::Autostart),
            FocusTarget::Row(RowId::UpdateStartup),
            FocusTarget::Row(RowId::ShowOsd),
            FocusTarget::Row(RowId::Unmute),
            FocusTarget::Row(RowId::AutoSyncOut),
            FocusTarget::Row(RowId::AutoSyncIn),
            FocusTarget::Row(RowId::Hotkey),
            FocusTarget::Row(RowId::FavouriteDevices),
            FocusTarget::Row(RowId::CycleDelay),
            FocusTarget::Row(RowId::HideDevices),
            FocusTarget::Row(RowId::SoundSettings),
            FocusTarget::Row(RowId::VolumeMixer),
            FocusTarget::CheckUpdates,
            FocusTarget::Close,
        ]
    }

    pub fn step_focus(current: Option<FocusTarget>, delta: i32) -> FocusTarget {
        let order = focus_order();
        let len = order.len() as i32;
        let Some(cur) = current else {
            return if delta >= 0 {
                order[0]
            } else {
                order[order.len() - 1]
            };
        };
        match order.iter().position(|target| *target == cur) {
            Some(pos) => order[((pos as i32 + delta).rem_euclid(len)) as usize],
            None => {
                if delta >= 0 {
                    order[0]
                } else {
                    order[order.len() - 1]
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::settings_ui::SystemLink;

        fn row_ids(layout: &SettingsLayout) -> Vec<RowId> {
            layout.rows.iter().map(|row| row.id).collect()
        }

        #[test]
        fn hide_row_is_always_present_with_no_conditional_rows() {
            let layout = settings_layout(96);
            assert!(row_ids(&layout).contains(&RowId::HideDevices));
            assert_eq!(
                row_ids(&layout),
                vec![
                    RowId::Autostart,
                    RowId::UpdateStartup,
                    RowId::ShowOsd,
                    RowId::Unmute,
                    RowId::AutoSyncOut,
                    RowId::AutoSyncIn,
                    RowId::Hotkey,
                    RowId::FavouriteDevices,
                    RowId::CycleDelay,
                    RowId::HideDevices,
                    RowId::SoundSettings,
                    RowId::VolumeMixer,
                ]
            );
        }

        #[test]
        fn layout_scales_and_stays_within_the_client_area() {
            let layout = settings_layout(144);
            assert_eq!(layout.client_w, 930);
            assert_eq!(layout.client_h, 540);
            for row in &layout.rows {
                assert!(row.rect.left >= 0 && row.rect.top >= 0);
                assert!(row.rect.right <= layout.client_w);
                assert!(row.rect.bottom <= layout.footer_top);
                assert!(row.rect.right - row.rect.left > 0);
                assert!(row.rect.bottom - row.rect.top > 0);
            }
            assert!(layout.updates_button.right <= layout.close_button.left);
            assert!(layout.close_button.right <= layout.client_w);
            assert!(layout.updates_button.bottom <= layout.client_h);
        }

        #[test]
        fn row_and_button_hit_testing_matches_layout() {
            let layout = settings_layout(96);
            let hide = layout
                .rows
                .iter()
                .find(|row| row.id == RowId::HideDevices)
                .expect("hide row");
            let cx = (hide.rect.left + hide.rect.right) / 2;
            let cy = (hide.rect.top + hide.rect.bottom) / 2;
            assert_eq!(layout.row_at(cx, cy), Some(RowId::HideDevices));
            assert_eq!(layout.row_at(0, 0), None);

            let close_cx = (layout.close_button.left + layout.close_button.right) / 2;
            let close_cy = (layout.close_button.top + layout.close_button.bottom) / 2;
            assert_eq!(
                layout.button_at(close_cx, close_cy),
                Some(FocusTarget::Close)
            );
            let updates_cx =
                (layout.updates_button.left + layout.updates_button.right) / 2;
            let updates_cy =
                (layout.updates_button.top + layout.updates_button.bottom) / 2;
            assert_eq!(
                layout.button_at(updates_cx, updates_cy),
                Some(FocusTarget::CheckUpdates)
            );
        }

        #[test]
        fn focus_navigation_moves_through_rows_and_wraps() {
            let first = step_focus(None, 1);
            assert_eq!(first, FocusTarget::Row(RowId::Autostart));
            let last = step_focus(None, -1);
            assert_eq!(last, FocusTarget::Close);

            let from_delay = step_focus(Some(FocusTarget::Row(RowId::CycleDelay)), 1);
            assert_eq!(from_delay, FocusTarget::Row(RowId::HideDevices));

            let from_hide = step_focus(Some(FocusTarget::Row(RowId::HideDevices)), 1);
            assert_eq!(from_hide, FocusTarget::Row(RowId::SoundSettings));

            let wrapped = step_focus(Some(FocusTarget::Close), 1);
            assert_eq!(wrapped, FocusTarget::Row(RowId::Autostart));
        }

        #[test]
        fn system_links_are_distinct() {
            assert_ne!(SystemLink::SoundSettings, SystemLink::VolumeMixer);
        }
    }
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, InvalidateRect, SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS,
        DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD,
        PAINTSTRUCT, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        EnableWindow, GetKeyState, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT,
        VK_SPACE, VK_TAB, VK_UP,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        LoadCursorW, PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetWindowLongPtrW,
        ShowWindow, TranslateMessage, GWLP_USERDATA, IDC_ARROW, MSG, SW_SHOW,
        WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
        WNDCLASSEXW, WS_CAPTION, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU,
    };

    use super::layout::{
        settings_layout, step_focus, FocusTarget, LayoutRect, RowId, CLIENT_H, CLIENT_W,
    };
    use super::{SettingsInit, SettingsOutcome, SystemLink};
    use crate::autostart;
    use crate::hotkey::{
        self, accent_colors, adjusted_window_size, centered_origin, client_rect, close_modal,
        cursor_monitor_dpi, dispatch_state, draw_button, draw_text, dwm_set, fill_solid,
        frame_solid, handle_dpi_change, is_dark_mode, lparam_xy, pt_in_rect, run_modal_dialog,
        scale_px, step_row_focus, AccentColors, CaptureResult, DialogPalette, OwnedFont,
    };
    use crate::log::log_line;
    use crate::settings::{self, AppSettings, HotkeyConfig};

    const SETTINGS_CLASS: PCWSTR = w!("WindowsAudioSwitcherSettingsWnd");
    const HIDDEN_CLASS: PCWSTR = w!("WindowsAudioSwitcherHiddenWnd");

    const HIDDEN_CLIENT_W: i32 = 380;
    const HIDDEN_PAD: i32 = 12;
    const HIDDEN_ROW_H: i32 = 34;
    const HIDDEN_FOOTER_H: i32 = 52;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ChildAction {
        Hotkey,
        FavouriteDevices,
        CycleDelay,
        HideDevices,
    }

    struct SettingsState {
        devices: Vec<(String, String)>,
        initial_hotkey: Option<HotkeyConfig>,
        autostart_enabled: bool,
        sync_roles: bool,
        sync_input_roles: bool,
        open_link: Option<SystemLink>,
        check_updates: bool,
        hovered: Option<RowId>,
        focused: Option<FocusTarget>,
        focus_visible: bool,
        hover_updates: bool,
        hover_close: bool,
        pending_action: Option<ChildAction>,
        child_active: bool,
        dark_mode: bool,
        accent: AccentColors,
        dpi: u32,
        header_font: OwnedFont,
        body_font: OwnedFont,
        check_font: OwnedFont,
        small_font: OwnedFont,
        done: AtomicBool,
    }

    impl SettingsState {
        fn new(
            init: SettingsInit,
            dpi: u32,
            dark_mode: bool,
            accent: AccentColors,
        ) -> Self {
            Self {
                devices: init.devices,
                initial_hotkey: settings::cycle_hotkey(),
                autostart_enabled: init.autostart_enabled,
                sync_roles: false,
                sync_input_roles: false,
                open_link: None,
                check_updates: false,
                hovered: None,
                focused: None,
                focus_visible: false,
                hover_updates: false,
                hover_close: false,
                pending_action: None,
                child_active: false,
                dark_mode,
                accent,
                dpi,
                header_font: OwnedFont::new(-11, dpi, FW_SEMIBOLD.0),
                body_font: OwnedFont::new(-14, dpi, FW_NORMAL.0),
                check_font: OwnedFont::new(-13, dpi, FW_SEMIBOLD.0),
                small_font: OwnedFont::new(-12, dpi, FW_NORMAL.0),
                done: AtomicBool::new(false),
            }
        }

        fn outcome(&self) -> SettingsOutcome {
            SettingsOutcome {
                autostart_enabled: self.autostart_enabled,
                hotkey_changed: settings::cycle_hotkey() != self.initial_hotkey,
                sync_roles: self.sync_roles,
                sync_input_roles: self.sync_input_roles,
                open_link: self.open_link,
                check_updates: self.check_updates,
            }
        }
    }

    fn to_rect(r: LayoutRect) -> RECT {
        RECT {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }

    fn toggle_checked(id: RowId, state: &SettingsState, snap: &AppSettings) -> bool {
        match id {
            RowId::Autostart => state.autostart_enabled,
            RowId::UpdateStartup => snap.update_check_on_startup,
            RowId::ShowOsd => snap.show_switch_osd,
            RowId::Unmute => snap.unmute_on_switch,
            RowId::AutoSyncOut => snap.auto_sync_roles,
            RowId::AutoSyncIn => snap.auto_sync_input_roles,
            _ => false,
        }
    }

    /// Count favorites that are currently listed in the Favourite Devices
    /// checklist (active, visible devices). Stale saved IDs for disconnected
    /// or hidden devices don't inflate the displayed count.
    fn favourite_count(state: &SettingsState, snap: &AppSettings) -> usize {
        state
            .devices
            .iter()
            .filter(|(id, _)| {
                !settings::is_hidden(snap, id) && settings::is_starred(snap, id)
            })
            .count()
    }

    fn row_value(id: RowId, state: &SettingsState, snap: &AppSettings) -> Option<String> {
        match id {
            RowId::Hotkey => Some(
                snap.cycle_hotkey
                    .as_ref()
                    .map(HotkeyConfig::display_label)
                    .unwrap_or_else(|| "None".to_string()),
            ),
            RowId::FavouriteDevices => Some(match favourite_count(state, snap) {
                0 => "None".to_string(),
                1 => "1 favourite".to_string(),
                count => format!("{count} favourites"),
            }),
            RowId::CycleDelay => Some(settings::format_delay_label(snap.cycle_delay_ms)),
            RowId::HideDevices => Some(match snap.hidden_devices.len() {
                0 => "None".to_string(),
                1 => "1 hidden".to_string(),
                count => format!("{count} hidden"),
            }),
            _ => None,
        }
    }

    fn toggle_setting_logged(label: &str, get: fn() -> bool, set: fn(bool)) -> bool {
        let next = !get();
        set(next);
        log_line(&format!(
            "{label}: {}",
            if next { "enabled" } else { "disabled" }
        ));
        next
    }

    /// Apply a row click/keypress. Returns `true` when the caller should close
    /// the settings window (system-settings shortcuts).
    unsafe fn activate_row(hwnd: HWND, state: &mut SettingsState, id: RowId) -> bool {
        match id {
            RowId::Autostart => {
                // Query live state on toggle so external Task Scheduler changes
                // are corrected instead of acting on a stale cache.
                let enabled = autostart::is_enabled();
                let res = if enabled {
                    autostart::disable()
                } else {
                    autostart::enable()
                };
                match res {
                    Ok(_) => {
                        let next = !enabled;
                        state.autostart_enabled = next;
                        log_line(&format!(
                            "autostart: {}",
                            if next { "enabled" } else { "disabled" }
                        ));
                    }
                    Err(err) => {
                        state.autostart_enabled = enabled;
                        log_line(&format!(
                            "autostart: {} failed: {err}",
                            if enabled { "disable" } else { "enable" }
                        ));
                    }
                }
                let _ = InvalidateRect(Some(hwnd), None, true);
                false
            }
            RowId::UpdateStartup => {
                toggle_setting_logged(
                    "update check on startup",
                    settings::update_check_enabled,
                    settings::set_update_check_enabled,
                );
                let _ = InvalidateRect(Some(hwnd), None, true);
                false
            }
            RowId::ShowOsd => {
                toggle_setting_logged(
                    "switch indicator",
                    settings::show_switch_osd_enabled,
                    settings::set_show_switch_osd_enabled,
                );
                let _ = InvalidateRect(Some(hwnd), None, true);
                false
            }
            RowId::Unmute => {
                toggle_setting_logged(
                    "unmute output on switch",
                    settings::unmute_on_switch_enabled,
                    settings::set_unmute_on_switch_enabled,
                );
                let _ = InvalidateRect(Some(hwnd), None, true);
                false
            }
            RowId::AutoSyncOut => {
                let next = toggle_setting_logged(
                    "auto-sync split roles",
                    settings::auto_sync_roles_enabled,
                    settings::set_auto_sync_roles_enabled,
                );
                state.sync_roles = next;
                let _ = InvalidateRect(Some(hwnd), None, true);
                false
            }
            RowId::AutoSyncIn => {
                let next = toggle_setting_logged(
                    "auto-sync split input roles",
                    settings::auto_sync_input_roles_enabled,
                    settings::set_auto_sync_input_roles_enabled,
                );
                state.sync_input_roles = next;
                let _ = InvalidateRect(Some(hwnd), None, true);
                false
            }
            RowId::Hotkey => {
                if state.pending_action.is_none() {
                    state.pending_action = Some(ChildAction::Hotkey);
                }
                false
            }
            RowId::FavouriteDevices => {
                if state.pending_action.is_none() {
                    state.pending_action = Some(ChildAction::FavouriteDevices);
                }
                false
            }
            RowId::CycleDelay => {
                if state.pending_action.is_none() {
                    state.pending_action = Some(ChildAction::CycleDelay);
                }
                false
            }
            RowId::HideDevices => {
                if state.pending_action.is_none() {
                    state.pending_action = Some(ChildAction::HideDevices);
                }
                false
            }
            RowId::SoundSettings => {
                state.open_link = Some(SystemLink::SoundSettings);
                true
            }
            RowId::VolumeMixer => {
                state.open_link = Some(SystemLink::VolumeMixer);
                true
            }
        }
    }

    /// Currently visible playback devices, starred first (same order the tray
    /// menu uses), rebuilt from the latest hidden-device settings.
    fn visible_device_items(
        devices: &[(String, String)],
        snap: &AppSettings,
    ) -> Vec<(String, String)> {
        let mut items: Vec<(String, String)> = devices
            .iter()
            .filter(|(id, _)| !settings::is_hidden(snap, id))
            .cloned()
            .collect();
        items.sort_by_key(|(id, _)| match settings::star_order(snap, id) {
            Some(idx) => (0usize, idx),
            None => (1usize, 0usize),
        });
        items
    }

    /// Saved hidden-device name without any UI "(disconnected)" decorations
    /// (including ones persisted by older builds).
    fn raw_hidden_name(name: &str) -> String {
        let mut raw = name;
        while let Some(stripped) = raw.strip_suffix(" (disconnected)") {
            raw = stripped;
        }
        raw.to_string()
    }

    /// Every known playback device as `(id, display_label, raw_name, hidden)`.
    /// Active devices come first (starred first); saved hidden devices that are
    /// no longer connected are appended so they can still be unhidden. The raw
    /// name is what gets persisted if a disconnected device is re-hidden.
    fn hide_device_items(
        state: &SettingsState,
        snap: &AppSettings,
    ) -> Vec<(String, String, String, bool)> {
        let mut items: Vec<(String, String, String, bool)> = state
            .devices
            .iter()
            .map(|(id, name)| {
                (
                    id.clone(),
                    name.clone(),
                    name.clone(),
                    settings::is_hidden(snap, id),
                )
            })
            .collect();
        items.sort_by_key(|(id, _, _, _)| match settings::star_order(snap, id) {
            Some(idx) => (0usize, idx),
            None => (1usize, 0usize),
        });
        for hidden in &snap.hidden_devices {
            if state
                .devices
                .iter()
                .any(|(id, _)| id.eq_ignore_ascii_case(&hidden.id))
            {
                continue;
            }
            let raw_name = raw_hidden_name(&hidden.name);
            let label = if raw_name.is_empty() {
                "Disconnected device".to_string()
            } else {
                format!("{raw_name} (disconnected)")
            };
            items.push((hidden.id.clone(), label, raw_name, true));
        }
        items
    }

    /// Execute a pending child-dialog action outside the window procedure so
    /// no `&mut SettingsState` borrow is live across the nested modal loop.
    unsafe fn handle_pending_action(
        state_raw: *mut SettingsState,
        hwnd: HWND,
        action: ChildAction,
    ) {
        {
            let state = &mut *state_raw;
            state.child_active = true;
            state.hovered = None;
            state.hover_updates = false;
            state.hover_close = false;
        }

        // Keep the parent window disabled while the owned-style child modal
        // runs, so it can't be closed out from under the nested loop.
        let _ = EnableWindow(hwnd, false);

        match action {
            ChildAction::Hotkey => {
                let existing = settings::cycle_hotkey();
                let result = hotkey::capture_hotkey(existing);
                match result {
                    CaptureResult::Set(hk) => {
                        settings::set_cycle_hotkey(Some(hk));
                    }
                    CaptureResult::Cleared => {
                        settings::set_cycle_hotkey(None);
                        log_line("hotkey: cleared");
                    }
                    CaptureResult::Cancelled => {}
                }
            }
            ChildAction::FavouriteDevices => {
                let devices = {
                    let state = &*state_raw;
                    let snap = settings::snapshot();
                    visible_device_items(&state.devices, &snap)
                };
                hotkey::edit_cycle_devices(devices);
            }
            ChildAction::CycleDelay => {
                let current = settings::cycle_delay_ms();
                if let Some(ms) = hotkey::edit_cycle_delay(current) {
                    settings::set_cycle_delay_ms(ms);
                    log_line(&format!(
                        "cycle delay: set to {}",
                        settings::format_delay_label(ms)
                    ));
                }
            }
            ChildAction::HideDevices => {
                let items = {
                    let state = &*state_raw;
                    let snap = settings::snapshot();
                    hide_device_items(state, &snap)
                };
                edit_device_list(items);
            }
        }

        let _ = EnableWindow(hwnd, true);
        {
            let state = &mut *state_raw;
            state.child_active = false;
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
        let _ = SetForegroundWindow(hwnd);
    }

    unsafe extern "system" fn settings_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        dispatch_state::<SettingsState>(
            hwnd,
            msg,
            wparam,
            lparam,
            |_| {},
            |hwnd, state, msg, wparam, lparam| match msg {
                WM_DPICHANGED => handle_dpi_change(
                    hwnd,
                    wparam,
                    lparam,
                    &mut state.dpi,
                    |dpi| {
                        state.header_font = OwnedFont::new(-11, dpi, FW_SEMIBOLD.0);
                        state.body_font = OwnedFont::new(-14, dpi, FW_NORMAL.0);
                        state.check_font = OwnedFont::new(-13, dpi, FW_SEMIBOLD.0);
                        state.small_font = OwnedFont::new(-12, dpi, FW_NORMAL.0);
                    },
                ),
                WM_MOUSEMOVE => {
                    if state.child_active {
                        return LRESULT(0);
                    }
                    let (x, y) = lparam_xy(lparam);
                    let layout = settings_layout(state.dpi);
                    let new_hovered = layout.row_at(x, y);
                    let button = layout.button_at(x, y);
                    let new_updates = matches!(button, Some(FocusTarget::CheckUpdates));
                    let new_close = matches!(button, Some(FocusTarget::Close));
                    if new_hovered != state.hovered
                        || new_updates != state.hover_updates
                        || new_close != state.hover_close
                    {
                        state.hovered = new_hovered;
                        state.hover_updates = new_updates;
                        state.hover_close = new_close;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    if state.child_active {
                        return LRESULT(0);
                    }
                    let (x, y) = lparam_xy(lparam);
                    let layout = settings_layout(state.dpi);
                    if let Some(button) = layout.button_at(x, y) {
                        match button {
                            FocusTarget::CheckUpdates => {
                                state.check_updates = true;
                                return close_modal(hwnd, &state.done);
                            }
                            FocusTarget::Close => {
                                return close_modal(hwnd, &state.done);
                            }
                            _ => {}
                        }
                    }
                    if let Some(id) = layout.row_at(x, y) {
                        state.focused = Some(FocusTarget::Row(id));
                        state.focus_visible = false;
                        if activate_row(hwnd, state, id) {
                            return close_modal(hwnd, &state.done);
                        }
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    LRESULT(0)
                }
                WM_KEYDOWN => {
                    if state.child_active {
                        return DefWindowProcW(hwnd, msg, wparam, lparam);
                    }
                    let vk = wparam.0 as u16;
                    let repeat = (lparam.0 & (1 << 30)) != 0;
                    if vk == VK_ESCAPE.0 {
                        if repeat {
                            return LRESULT(0);
                        }
                        return close_modal(hwnd, &state.done);
                    }
                    if vk == VK_TAB.0 {
                        if repeat {
                            return LRESULT(0);
                        }
                        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                        let delta = if shift { -1 } else { 1 };
                        state.focused = Some(step_focus(state.focused, delta));
                        state.focus_visible = true;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                        return LRESULT(0);
                    }
                    let back = vk == VK_UP.0 || vk == VK_LEFT.0;
                    let forward = vk == VK_DOWN.0 || vk == VK_RIGHT.0;
                    if back || forward {
                        let delta = if back { -1 } else { 1 };
                        state.focused = Some(step_focus(state.focused, delta));
                        state.focus_visible = true;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                        return LRESULT(0);
                    }
                    if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                        if repeat {
                            return LRESULT(0);
                        }
                        let Some(target) = state.focused else {
                            return LRESULT(0);
                        };
                        match target {
                            FocusTarget::Row(id) => {
                                if activate_row(hwnd, state, id) {
                                    return close_modal(hwnd, &state.done);
                                }
                                let _ = InvalidateRect(Some(hwnd), None, true);
                            }
                            FocusTarget::CheckUpdates => {
                                state.check_updates = true;
                                return close_modal(hwnd, &state.done);
                            }
                            FocusTarget::Close => {
                                return close_modal(hwnd, &state.done);
                            }
                        }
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

                    let snap = settings::snapshot();
                    let layout = settings_layout(state.dpi);

                    for header in &layout.headers {
                        draw_text(
                            hdc,
                            state.header_font.raw(),
                            pal.muted,
                            to_rect(header.rect),
                            header.text,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                        );
                    }

                    for row in &layout.rows {
                        let row_rc = to_rect(row.rect);
                        if !state.child_active && state.hovered == Some(row.id) {
                            fill_solid(hdc, row_rc, pal.hover_bg);
                        }
                        let focused = state.focus_visible
                            && !state.child_active
                            && state.focused == Some(FocusTarget::Row(row.id));

                        if row.id.is_toggle() {
                            let cb_size = scale_px(16, state.dpi);
                            let cb_left = row_rc.left + scale_px(8, state.dpi);
                            let cb_top = row_rc.top + ((row_rc.bottom - row_rc.top) - cb_size) / 2;
                            let cb_rc = RECT {
                                left: cb_left,
                                top: cb_top,
                                right: cb_left + cb_size,
                                bottom: cb_top + cb_size,
                            };
                            if toggle_checked(row.id, state, &snap) {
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
                                    left: row_rc.left + scale_px(34, state.dpi),
                                    top: row_rc.top,
                                    right: row_rc.right - scale_px(8, state.dpi),
                                    bottom: row_rc.bottom,
                                },
                                row.id.label(),
                                DT_LEFT
                                    | DT_VCENTER
                                    | DT_SINGLELINE
                                    | DT_END_ELLIPSIS
                                    | DT_NOPREFIX,
                            );
                        } else {
                            let value = row_value(row.id, state, &snap);
                            let label_right = if value.is_some() {
                                row_rc.right - scale_px(142, state.dpi)
                            } else {
                                row_rc.right - scale_px(24, state.dpi)
                            };
                            draw_text(
                                hdc,
                                state.body_font.raw(),
                                pal.fg,
                                RECT {
                                    left: row_rc.left + scale_px(10, state.dpi),
                                    top: row_rc.top,
                                    right: label_right,
                                    bottom: row_rc.bottom,
                                },
                                row.id.label(),
                                DT_LEFT
                                    | DT_VCENTER
                                    | DT_SINGLELINE
                                    | DT_END_ELLIPSIS
                                    | DT_NOPREFIX,
                            );
                            if let Some(value) = value {
                                draw_text(
                                    hdc,
                                    state.body_font.raw(),
                                    pal.muted,
                                    RECT {
                                        left: row_rc.right - scale_px(140, state.dpi),
                                        top: row_rc.top,
                                        right: row_rc.right - scale_px(20, state.dpi),
                                        bottom: row_rc.bottom,
                                    },
                                    &value,
                                    DT_RIGHT
                                        | DT_VCENTER
                                        | DT_SINGLELINE
                                        | DT_END_ELLIPSIS
                                        | DT_NOPREFIX,
                                );
                            }
                            draw_text(
                                hdc,
                                state.body_font.raw(),
                                pal.muted,
                                RECT {
                                    left: row_rc.right - scale_px(18, state.dpi),
                                    top: row_rc.top,
                                    right: row_rc.right - scale_px(6, state.dpi),
                                    bottom: row_rc.bottom,
                                },
                                "\u{203A}",
                                DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
                            );
                        }

                        if focused {
                            frame_solid(hdc, row_rc, state.accent.text);
                        }
                    }

                    // Footer divider, version label and buttons.
                    let footer_top = layout.footer_top;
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
                    draw_text(
                        hdc,
                        state.small_font.raw(),
                        pal.muted,
                        to_rect(layout.version),
                        &format!("v{}", env!("CARGO_PKG_VERSION")),
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );

                    let updates_focused = state.focus_visible
                        && state.focused == Some(FocusTarget::CheckUpdates);
                    let close_focused = state.focus_visible
                        && state.focused == Some(FocusTarget::Close);
                    draw_button(
                        hdc,
                        state.body_font.raw(),
                        to_rect(layout.updates_button),
                        "Check for updates",
                        Some(if state.hover_updates {
                            pal.btn_hover
                        } else {
                            pal.btn_bg
                        }),
                        Some(if updates_focused {
                            state.accent.text
                        } else {
                            pal.delay_divider
                        }),
                        pal.fg,
                    );
                    draw_button(
                        hdc,
                        state.body_font.raw(),
                        to_rect(layout.close_button),
                        "Close",
                        Some(if state.hover_close {
                            state.accent.hover
                        } else {
                            state.accent.fill
                        }),
                        Some(if close_focused {
                            state.accent.text
                        } else {
                            state.accent.fill
                        }),
                        state.accent.on_fill,
                    );

                    SelectObject(hdc, old_font);
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_CLOSE => {
                    if state.child_active {
                        LRESULT(0)
                    } else {
                        close_modal(hwnd, &state.done)
                    }
                }
                WM_DESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    state.done.store(true, Ordering::Release);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            },
        )
    }

    unsafe fn run_settings_modal(init: SettingsInit) -> Option<SettingsState> {
        let hmodule = GetModuleHandleW(None).ok()?;
        let hinstance: HINSTANCE = hmodule.into();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinstance,
            hIcon: crate::tray::load_app_icon(hinstance, false),
            hIconSm: crate::tray::load_app_icon(hinstance, true),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: SETTINGS_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let dpi = cursor_monitor_dpi();
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_TOPMOST;
        let (win_w, win_h) = adjusted_window_size(CLIENT_W, CLIENT_H, style, ex_style, dpi);
        let (x, y) = centered_origin(win_w, win_h);
        let dark_mode = is_dark_mode();
        let accent = accent_colors(dark_mode);
        let state_raw = Box::into_raw(Box::new(SettingsState::new(
            init, dpi, dark_mode, accent,
        )));

        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            SETTINGS_CLASS,
            w!("Windows Audio Switcher Settings"),
            style,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance),
            Some(state_raw as *const c_void),
        ) else {
            drop(Box::from_raw(state_raw));
            return None;
        };

        if dark_mode {
            let enabled: i32 = 1;
            dwm_set(hwnd, windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE, &enabled);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        let mut msg = MSG::default();
        loop {
            if (*state_raw).done.load(Ordering::Acquire) {
                break;
            }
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
            if (*state_raw).done.load(Ordering::Acquire) {
                break;
            }
            let action = (*state_raw).pending_action.take();
            if let Some(action) = action {
                handle_pending_action(state_raw, hwnd, action);
            }
        }

        if !(*state_raw).done.load(Ordering::Acquire) {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }

        Some(*Box::from_raw(state_raw))
    }

    /// Open the modal Settings window and return side effects for the tray.
    pub fn show_settings(init: SettingsInit) -> SettingsOutcome {
        let fallback_autostart = init.autostart_enabled;
        unsafe { run_settings_modal(init) }
            .map(|state| state.outcome())
            .unwrap_or_else(|| SettingsOutcome {
                autostart_enabled: fallback_autostart,
                ..Default::default()
            })
    }

    // ---- Hide Devices checkbox checklist dialog ----

    struct DeviceListDialogState {
        items: Vec<(String, String, String, bool)>,
        hover_row: Option<usize>,
        focused_row: Option<usize>,
        focus_visible: bool,
        hover_done: bool,
        dark_mode: bool,
        accent: AccentColors,
        dpi: u32,
        body_font: OwnedFont,
        check_font: OwnedFont,
        done: AtomicBool,
    }

    fn done_button_rect(client_w: i32, client_h: i32, dpi: u32) -> RECT {
        let pad = scale_px(HIDDEN_PAD, dpi);
        let top = client_h - scale_px(HIDDEN_FOOTER_H, dpi) + scale_px(10, dpi);
        RECT {
            left: client_w - pad - scale_px(76, dpi),
            top,
            right: client_w - pad,
            bottom: top + scale_px(30, dpi),
        }
    }

    fn hit_test_hidden_row(
        x: i32,
        y: i32,
        client_w: i32,
        item_count: usize,
        dpi: u32,
    ) -> Option<usize> {
        let pad = scale_px(HIDDEN_PAD, dpi);
        let row_h = scale_px(HIDDEN_ROW_H, dpi).max(1);
        if x < pad || x >= client_w - pad || y < pad {
            return None;
        }
        let idx = ((y - pad) / row_h) as usize;
        (idx < item_count).then_some(idx)
    }

    unsafe fn toggle_hide_row(hwnd: HWND, state: &mut DeviceListDialogState, idx: usize) {
        let Some((id, label, raw_name, hidden)) = state.items.get_mut(idx) else {
            return;
        };
        *hidden = !*hidden;
        if *hidden {
            settings::hide_device(id, raw_name);
            log_line(&format!("devices: hid '{label}'"));
        } else {
            settings::unhide_device(id);
            log_line(&format!("devices: restored '{label}'"));
        }
        let _ = InvalidateRect(Some(hwnd), None, true);
    }

    unsafe extern "system" fn device_list_dlg_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        dispatch_state::<DeviceListDialogState>(
            hwnd,
            msg,
            wparam,
            lparam,
            |_| {},
            |hwnd, state, msg, wparam, lparam| match msg {
                WM_DPICHANGED => handle_dpi_change(
                    hwnd,
                    wparam,
                    lparam,
                    &mut state.dpi,
                    |dpi| {
                        state.body_font = OwnedFont::new(-14, dpi, FW_NORMAL.0);
                        state.check_font = OwnedFont::new(-13, dpi, FW_SEMIBOLD.0);
                    },
                ),
                WM_MOUSEMOVE => {
                    let rc = client_rect(hwnd);
                    let (x, y) = lparam_xy(lparam);
                    let new_row =
                        hit_test_hidden_row(x, y, rc.right, state.items.len(), state.dpi);
                    let new_done =
                        pt_in_rect(done_button_rect(rc.right, rc.bottom, state.dpi), x, y);
                    if new_row != state.hover_row || new_done != state.hover_done {
                        state.hover_row = new_row;
                        state.hover_done = new_done;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let rc = client_rect(hwnd);
                    let (x, y) = lparam_xy(lparam);
                    if let Some(idx) =
                        hit_test_hidden_row(x, y, rc.right, state.items.len(), state.dpi)
                    {
                        state.focused_row = Some(idx);
                        state.focus_visible = false;
                        toggle_hide_row(hwnd, state, idx);
                        return LRESULT(0);
                    }
                    if pt_in_rect(
                        done_button_rect(rc.right, rc.bottom, state.dpi),
                        x,
                        y,
                    ) {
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
                        toggle_hide_row(hwnd, state, idx);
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

                    let pad = scale_px(HIDDEN_PAD, state.dpi);
                    let row_h = scale_px(HIDDEN_ROW_H, state.dpi);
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
                            "No playback devices",
                            DT_CENTER | DT_SINGLELINE | DT_VCENTER,
                        );
                    } else {
                        let cb_size = scale_px(16, state.dpi);
                        let cb_left_off = scale_px(8, state.dpi);
                        let text_left_off = scale_px(34, state.dpi);
                        for (idx, (_, label, _, hidden)) in state.items.iter().enumerate() {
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
                            if *hidden {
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
                                    right: rc.right - pad - scale_px(8, state.dpi),
                                    bottom: top + row_h,
                                },
                                label,
                                DT_LEFT
                                    | DT_VCENTER
                                    | DT_SINGLELINE
                                    | DT_END_ELLIPSIS
                                    | DT_NOPREFIX,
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

                    let footer_top = rc.bottom - scale_px(HIDDEN_FOOTER_H, state.dpi);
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
                    let done_rc = done_button_rect(rc.right, rc.bottom, state.dpi);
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
            },
        )
    }

    fn edit_device_list(items: Vec<(String, String, String, bool)>) {
        let client_h =
            HIDDEN_PAD + (items.len().max(1) as i32) * HIDDEN_ROW_H + HIDDEN_FOOTER_H;
        let initial_focus = if items.is_empty() { None } else { Some(0) };
        let _ = run_modal_dialog(
            HIDDEN_CLASS,
            w!("Hide Devices"),
            device_list_dlg_proc,
            HIDDEN_CLIENT_W,
            client_h,
            |dpi, dark_mode, accent| DeviceListDialogState {
                items,
                hover_row: None,
                focused_row: initial_focus,
                focus_visible: false,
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
}
