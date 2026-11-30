//! Persisted user preferences (`%LOCALAPPDATA%\com.audioswitch.app\settings.json`).
//!
//! Cached in memory behind a mutex so opening the tray menu never touches disk.
//! Automatically migrates legacy `settings.txt` ("true"/"false") on first load.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::log::{app_data_dir, log_line};

/// Win32 modifier bitmask values (matches `MOD_ALT`, `MOD_CONTROL`, `MOD_SHIFT`, `MOD_WIN`).
pub const MOD_ALT_BIT: u32 = 0x0001;
pub const MOD_CTRL_BIT: u32 = 0x0002;
pub const MOD_SHIFT_BIT: u32 = 0x0004;
pub const MOD_WIN_BIT: u32 = 0x0008;

/// Customizable global hotkey for cycling starred (or recent) audio devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyConfig {
    /// Bitmask of `MOD_ALT_BIT` / `MOD_CTRL_BIT` / `MOD_SHIFT_BIT` / `MOD_WIN_BIT`.
    pub modifiers: u32,
    /// Windows virtual-key code (`VK_*`).
    pub vk: u32,
}

impl HotkeyConfig {
    /// Human-readable label such as `"Ctrl+Alt+A"` or `"F9"`.
    pub fn display_label(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(5);
        if (self.modifiers & MOD_CTRL_BIT) != 0 {
            parts.push("Ctrl".to_string());
        }
        if (self.modifiers & MOD_ALT_BIT) != 0 {
            parts.push("Alt".to_string());
        }
        if (self.modifiers & MOD_SHIFT_BIT) != 0 {
            parts.push("Shift".to_string());
        }
        if (self.modifiers & MOD_WIN_BIT) != 0 {
            parts.push("Win".to_string());
        }
        parts.push(vk_display_name(self.vk));
        parts.join("+")
    }
}

/// A hidden playback endpoint (stores last known friendly name so disconnected
/// hidden devices still show a recognizable label in `Hidden devices`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenDevice {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// Persisted application settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub update_check_on_startup: bool,
    /// When enabled, automatically unifies all 3 roles whenever Windows or
    /// another app changes only the Multimedia default and splits roles.
    pub auto_sync_roles: bool,
    /// Ordered list of starred playback device IDs to cycle through.
    pub starred_devices: Vec<String>,
    /// Playback devices hidden from the main menu (`Shift+Click` to hide).
    pub hidden_devices: Vec<HiddenDevice>,
    /// Optional global hotkey that cycles starred devices (or toggles last 2).
    pub cycle_hotkey: Option<HotkeyConfig>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            update_check_on_startup: true,
            auto_sync_roles: true,
            starred_devices: Vec::new(),
            hidden_devices: Vec::new(),
            cycle_hotkey: None,
        }
    }
}

static SETTINGS: OnceLock<Mutex<AppSettings>> = OnceLock::new();

fn json_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("settings.json"))
}

fn legacy_txt_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("settings.txt"))
}

fn load_from_disk() -> AppSettings {
    if let Some(path) = json_path() {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<AppSettings>(&raw) {
                Ok(parsed) => return parsed,
                Err(err) => log_line(&format!("settings: failed to parse settings.json: {err}")),
            }
        }
    }

    // One-time migration from legacy v1.0.x `settings.txt`.
    let mut migrated = AppSettings::default();
    if let Some(legacy) = legacy_txt_path() {
        if let Ok(raw) = std::fs::read_to_string(&legacy) {
            migrated.update_check_on_startup = raw.trim() == "true";
            save_to_disk(&migrated);
            let _ = std::fs::remove_file(&legacy);
        }
    }
    migrated
}

fn save_to_disk(settings: &AppSettings) {
    let Some(path) = json_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(settings) {
        Ok(json) => {
            if let Err(err) = std::fs::write(&path, json) {
                log_line(&format!("settings: write failed: {err}"));
            }
        }
        Err(err) => log_line(&format!("settings: serialize failed: {err}")),
    }
}

fn store() -> &'static Mutex<AppSettings> {
    SETTINGS.get_or_init(|| Mutex::new(load_from_disk()))
}

fn update<R>(f: impl FnOnce(&mut AppSettings) -> R) -> R {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    let out = f(&mut guard);
    save_to_disk(&guard);
    out
}

pub fn snapshot() -> AppSettings {
    store().lock().unwrap_or_else(|p| p.into_inner()).clone()
}

pub fn update_check_enabled() -> bool {
    store()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .update_check_on_startup
}

pub fn set_update_check_enabled(enabled: bool) {
    update(|s| s.update_check_on_startup = enabled);
}

pub fn auto_sync_roles_enabled() -> bool {
    store()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .auto_sync_roles
}

pub fn set_auto_sync_roles_enabled(enabled: bool) {
    update(|s| s.auto_sync_roles = enabled);
}

pub fn cycle_hotkey() -> Option<HotkeyConfig> {
    store()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .cycle_hotkey
}

pub fn set_cycle_hotkey(hotkey: Option<HotkeyConfig>) {
    update(|s| s.cycle_hotkey = hotkey);
}

pub fn toggle_starred(device_id: &str) -> bool {
    update(|s| {
        if let Some(pos) = s
            .starred_devices
            .iter()
            .position(|id| id.eq_ignore_ascii_case(device_id))
        {
            s.starred_devices.remove(pos);
            false
        } else {
            s.starred_devices.push(device_id.to_string());
            true
        }
    })
}

pub fn clear_starred() {
    update(|s| s.starred_devices.clear());
}

pub fn hide_device(device_id: &str, device_name: &str) {
    update(|s| {
        if let Some(existing) = s
            .hidden_devices
            .iter_mut()
            .find(|h| h.id.eq_ignore_ascii_case(device_id))
        {
            existing.name = device_name.to_string();
        } else {
            s.hidden_devices.push(HiddenDevice {
                id: device_id.to_string(),
                name: device_name.to_string(),
            });
        }
        // A hidden device shouldn't silently stay in the cycle list.
        s.starred_devices
            .retain(|id| !id.eq_ignore_ascii_case(device_id));
    });
}

pub fn unhide_device(device_id: &str) {
    update(|s| {
        s.hidden_devices
            .retain(|h| !h.id.eq_ignore_ascii_case(device_id));
    });
}

pub fn unhide_all() {
    update(|s| s.hidden_devices.clear());
}

pub fn is_starred(settings: &AppSettings, device_id: &str) -> bool {
    settings
        .starred_devices
        .iter()
        .any(|id| id.eq_ignore_ascii_case(device_id))
}

pub fn is_hidden(settings: &AppSettings, device_id: &str) -> bool {
    settings
        .hidden_devices
        .iter()
        .any(|h| h.id.eq_ignore_ascii_case(device_id))
}

/// Pick the next device ID to switch to when the user triggers the cycler
/// (global hotkey or middle-click).
///
/// - When 2+ currently active devices are starred, cycles through them in
///   starred order (wrapping around, skipping disconnected devices).
/// - Otherwise, falls back to toggling between the current default and
///   `previous_id` (if still active), or advancing to the next visible device.
pub fn pick_next_cycle_target(
    active_ids: &[String],
    current_default_id: Option<&str>,
    previous_id: Option<&str>,
    settings: &AppSettings,
) -> Option<String> {
    // 1. Starred device cycle (preserve the user's starred ordering).
    let active_starred: Vec<&str> = settings
        .starred_devices
        .iter()
        .filter_map(|star| {
            active_ids
                .iter()
                .find(|id| id.eq_ignore_ascii_case(star))
                .map(|id| id.as_str())
        })
        .collect();

    if active_starred.len() >= 2 {
        if let Some(cur) = current_default_id {
            if let Some(pos) = active_starred
                .iter()
                .position(|id| id.eq_ignore_ascii_case(cur))
            {
                let next = active_starred[(pos + 1) % active_starred.len()];
                return Some(next.to_string());
            }
        }
        return Some(active_starred[0].to_string());
    }

    // If exactly 1 active device is starred and it isn't the current default,
    // jump straight to it; if it IS current, fall back to previous_id.
    if active_starred.len() == 1 {
        let star = active_starred[0];
        if current_default_id
            .map(|c| !c.eq_ignore_ascii_case(star))
            .unwrap_or(true)
        {
            return Some(star.to_string());
        }
    }

    // 2. Fallback: toggle back to the previous device if it's active and visible.
    if let Some(prev) = previous_id {
        let is_different = current_default_id
            .map(|c| !c.eq_ignore_ascii_case(prev))
            .unwrap_or(true);
        if is_different && !is_hidden(settings, prev) {
            if let Some(found) = active_ids.iter().find(|id| id.eq_ignore_ascii_case(prev)) {
                return Some(found.clone());
            }
        }
    }

    // 3. Final fallback: cycle through all active visible devices.
    let visible: Vec<&str> = active_ids
        .iter()
        .filter(|id| !is_hidden(settings, id))
        .map(|id| id.as_str())
        .collect();

    if visible.len() < 2 {
        return None;
    }
    if let Some(cur) = current_default_id {
        if let Some(pos) = visible.iter().position(|id| id.eq_ignore_ascii_case(cur)) {
            return Some(visible[(pos + 1) % visible.len()].to_string());
        }
    }
    Some(visible[0].to_string())
}

/// Convert a Windows virtual-key code into a clean display name.
pub fn vk_display_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x20 => "Space".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x21 => "PgUp".to_string(),
        0x22 => "PgDn".to_string(),
        0x23 => "End".to_string(),
        0x24 => "Home".to_string(),
        0x25 => "Left".to_string(),
        0x26 => "Up".to_string(),
        0x27 => "Right".to_string(),
        0x28 => "Down".to_string(),
        0x2D => "Ins".to_string(),
        0x2E => "Del".to_string(),
        0xBA => ";".to_string(),
        0xBB => "=".to_string(),
        0xBC => ",".to_string(),
        0xBD => "-".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xC0 => "`".to_string(),
        0xDB => "[".to_string(),
        0xDC => "\\".to_string(),
        0xDD => "]".to_string(),
        0xDE => "'".to_string(),
        0x6A => "Num*".to_string(),
        0x6B => "Num+".to_string(),
        0x6D => "Num-".to_string(),
        0x6E => "Num.".to_string(),
        0x6F => "Num/".to_string(),
        0x13 => "Pause".to_string(),
        0x91 => "ScrollLock".to_string(),
        0xAD => "VolumeMute".to_string(),
        0xAE => "VolumeDown".to_string(),
        0xAF => "VolumeUp".to_string(),
        0xB0 => "MediaNext".to_string(),
        0xB1 => "MediaPrev".to_string(),
        0xB2 => "MediaStop".to_string(),
        0xB3 => "MediaPlay".to_string(),
        other => {
            #[cfg(target_os = "windows")]
            {
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    GetKeyNameTextW, MapVirtualKeyW, MAPVK_VK_TO_VSC,
                };
                let scan = unsafe { MapVirtualKeyW(other, MAPVK_VK_TO_VSC) };
                if scan != 0 {
                    let mut buf = [0u16; 64];
                    let len = unsafe { GetKeyNameTextW((scan << 16) as i32, &mut buf) };
                    if len > 0 {
                        return String::from_utf16_lossy(&buf[..len as usize]);
                    }
                }
            }
            format!("0x{other:02X}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_label_formats_modifiers_and_key() {
        let hk = HotkeyConfig {
            modifiers: MOD_CTRL_BIT | MOD_ALT_BIT,
            vk: 0x41, // 'A'
        };
        assert_eq!(hk.display_label(), "Ctrl+Alt+A");

        let f9 = HotkeyConfig {
            modifiers: 0,
            vk: 0x78, // F9
        };
        assert_eq!(f9.display_label(), "F9");
    }

    #[test]
    fn cycler_cycles_starred_in_order_and_skips_disconnected() {
        let active = vec!["a".into(), "b".into(), "d".into()];
        let settings = AppSettings {
            starred_devices: vec!["a".into(), "c".into(), "d".into()], // "c" unplugged
            ..Default::default()
        };

        assert_eq!(
            pick_next_cycle_target(&active, Some("a"), None, &settings).as_deref(),
            Some("d")
        );
        assert_eq!(
            pick_next_cycle_target(&active, Some("d"), None, &settings).as_deref(),
            Some("a")
        );
        // If current device isn't starred, jump to the first active starred device.
        assert_eq!(
            pick_next_cycle_target(&active, Some("b"), None, &settings).as_deref(),
            Some("a")
        );
    }

    #[test]
    fn cycler_falls_back_to_previous_device_then_visible_devices() {
        let active = vec!["a".into(), "b".into(), "c".into()];
        let settings = AppSettings {
            hidden_devices: vec![HiddenDevice {
                id: "c".into(),
                name: "Monitor HDMI".into(),
            }],
            ..Default::default()
        };

        // Uses previous_id when no stars set.
        assert_eq!(
            pick_next_cycle_target(&active, Some("a"), Some("b"), &settings).as_deref(),
            Some("b")
        );
        // Skips hidden "c" when cycling visible devices.
        assert_eq!(
            pick_next_cycle_target(&active, Some("b"), None, &settings).as_deref(),
            Some("a")
        );
    }
}
