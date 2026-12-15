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

/// Maximum configurable gated cycle delay (10 seconds).
pub const MAX_CYCLE_DELAY_MS: u32 = 10_000;
const DEFAULT_CYCLE_DELAY_MS: u32 = 2_500;

pub const MODIFIER_VKS: [(u32, u32); 11] = [
    (0x11, MOD_CTRL_BIT),  // VK_CONTROL
    (0xA2, MOD_CTRL_BIT),  // VK_LCONTROL
    (0xA3, MOD_CTRL_BIT),  // VK_RCONTROL
    (0x12, MOD_ALT_BIT),   // VK_MENU
    (0xA4, MOD_ALT_BIT),   // VK_LMENU
    (0xA5, MOD_ALT_BIT),   // VK_RMENU
    (0x10, MOD_SHIFT_BIT), // VK_SHIFT
    (0xA0, MOD_SHIFT_BIT), // VK_LSHIFT
    (0xA1, MOD_SHIFT_BIT), // VK_RSHIFT
    (0x5B, MOD_WIN_BIT),   // VK_LWIN
    (0x5C, MOD_WIN_BIT),   // VK_RWIN
];

/// Return the `MOD_*_BIT` flag if `vk` is a modifier key.
pub fn modifier_bit_for_vk(vk: u32) -> Option<u32> {
    MODIFIER_VKS
        .iter()
        .find_map(|&(mod_vk, bit)| (mod_vk == vk).then_some(bit))
}

/// Return human-readable modifier names for a Win32 modifier bitmask.
pub fn modifier_names(mods: u32) -> Vec<&'static str> {
    [
        (MOD_CTRL_BIT, "Ctrl"),
        (MOD_ALT_BIT, "Alt"),
        (MOD_SHIFT_BIT, "Shift"),
        (MOD_WIN_BIT, "Win"),
    ]
    .into_iter()
    .filter_map(|(bit, name)| ((mods & bit) != 0).then_some(name))
    .collect()
}

/// Customizable global hotkey for cycling starred (or recent) audio devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyConfig {
    /// Bitmask of `MOD_ALT_BIT` / `MOD_CTRL_BIT` / `MOD_SHIFT_BIT` / `MOD_WIN_BIT`.
    pub modifiers: u32,
    /// Primary Windows virtual-key code (`VK_*`).
    pub vk: u32,
    /// Additional non-modifier virtual-key codes for multi-key chords.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_vks: Vec<u32>,
}

impl HotkeyConfig {
    /// Iterate over all non-modifier virtual-key codes in the combination.
    pub fn vks(&self) -> impl Iterator<Item = u32> + '_ {
        std::iter::once(self.vk).chain(self.extra_vks.iter().copied())
    }

    /// True when the binding requires 2+ non-modifier keys (handled via LL hook).
    pub fn is_chord(&self) -> bool {
        !self.extra_vks.is_empty()
    }

    /// True when the binding is eligible for hotkey blocking (1+ modifier and 1 key).
    pub fn supports_blocking(&self) -> bool {
        self.modifiers != 0 && self.extra_vks.is_empty()
    }

    /// True when `vk` is one of the bound non-modifier virtual-key codes.
    pub fn contains_vk(&self, vk: u32) -> bool {
        self.vks().any(|k| k == vk)
    }

    /// True when `held_vks` (plus any externally observed `extra_mods`) has the
    /// exact modifiers and exact non-modifier keys required by this binding.
    pub fn matches_held_keys_with_mods(&self, held_vks: &[u32], extra_mods: u32) -> bool {
        let held_mods: u32 = held_vks
            .iter()
            .filter_map(|&vk| modifier_bit_for_vk(vk))
            .fold(extra_mods, |acc, bit| acc | bit);
        held_mods == self.modifiers
            && self.vks().all(|req| held_vks.contains(&req))
            && held_vks
                .iter()
                .all(|&vk| modifier_bit_for_vk(vk).is_some() || self.contains_vk(vk))
    }

    /// True when `held_vks` has the exact modifiers and non-modifier keys required by this binding.
    pub fn matches_held_keys(&self, held_vks: &[u32]) -> bool {
        self.matches_held_keys_with_mods(held_vks, 0)
    }

    /// Human-readable label such as `"Ctrl+Alt+A"`, `"Alt+`+1"`, or `"F9"`.
    pub fn display_label(&self) -> String {
        let mut parts: Vec<String> = modifier_names(self.modifiers)
            .into_iter()
            .map(str::to_string)
            .collect();
        for vk in self.vks() {
            parts.push(vk_display_name(vk));
        }
        parts.join("+")
    }
}

/// Action returned by [`HotkeyHookState`] for a keyboard hook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookKeyEvent {
    pub trigger: bool,
    pub swallow: bool,
}

/// Stateful matcher for `WH_KEYBOARD_LL` hotkey blocking and multi-key chords.
#[derive(Debug, Clone)]
pub struct HotkeyHookState {
    config: HotkeyConfig,
    held_vks: Vec<u32>,
    swallowed_vks: Vec<u32>,
    triggered: bool,
}

impl HotkeyHookState {
    pub fn new(config: HotkeyConfig) -> Self {
        Self {
            config,
            held_vks: Vec::new(),
            swallowed_vks: Vec::new(),
            triggered: false,
        }
    }

    pub fn on_key_up(&mut self, vk: u32) -> HookKeyEvent {
        self.held_vks.retain(|&k| k != vk);
        if !self.config.matches_held_keys(&self.held_vks) {
            self.triggered = false;
        }
        let swallow = if let Some(pos) = self.swallowed_vks.iter().position(|&k| k == vk) {
            self.swallowed_vks.remove(pos);
            true
        } else {
            false
        };
        HookKeyEvent {
            trigger: false,
            swallow,
        }
    }

    pub fn on_key_down(
        &mut self,
        vk: u32,
        live_mods: u32,
        is_physically_down: impl Fn(u32) -> bool,
    ) -> HookKeyEvent {
        self.on_key_down_lazy(vk, || live_mods, is_physically_down)
    }

    /// Like [`Self::on_key_down`], but only samples live modifiers when the
    /// event actually needs them (bound keys or active swallowed/triggered
    /// state), avoiding system calls for unrelated key presses.
    pub fn on_key_down_lazy(
        &mut self,
        vk: u32,
        compute_live_mods: impl FnOnce() -> u32,
        is_physically_down: impl Fn(u32) -> bool,
    ) -> HookKeyEvent {
        let mut compute_live_mods = Some(compute_live_mods);
        let mut live_mods_cache: Option<u32> = None;

        let mut keep_swallowed = self.config.modifiers == 0;
        if self.config.modifiers != 0
            && (!self.swallowed_vks.is_empty() || self.triggered)
        {
            let live_mods = *live_mods_cache
                .get_or_insert_with(|| (compute_live_mods.take().unwrap())());
            let required_mods_live =
                (live_mods & self.config.modifiers) == self.config.modifiers;
            if !required_mods_live {
                self.swallowed_vks.clear();
                self.triggered = false;
            }
            keep_swallowed = required_mods_live;
        }
        // Drop stale keys missed across Alt+Tab / lock screen, but keep swallowed
        // keys while the required modifiers are still physically held.
        self.held_vks.retain(|&k| {
            (keep_swallowed && self.swallowed_vks.contains(&k)) || is_physically_down(k)
        });

        let was_held = self.held_vks.contains(&vk);
        if !was_held {
            self.held_vks.push(vk);
        }

        if self.swallowed_vks.contains(&vk) {
            return HookKeyEvent {
                trigger: false,
                swallow: true,
            };
        }

        if was_held || modifier_bit_for_vk(vk).is_some() || !self.config.contains_vk(vk) {
            return HookKeyEvent {
                trigger: false,
                swallow: false,
            };
        }

        let live_mods = *live_mods_cache
            .get_or_insert_with(|| (compute_live_mods.take().unwrap())());
        if self
            .config
            .matches_held_keys_with_mods(&self.held_vks, live_mods)
        {
            let trigger = !self.triggered;
            self.triggered = true;
            if !self.swallowed_vks.contains(&vk) {
                self.swallowed_vks.push(vk);
            }
            return HookKeyEvent {
                trigger,
                swallow: true,
            };
        }

        HookKeyEvent {
            trigger: false,
            swallow: false,
        }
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
    /// When enabled, automatically unifies input (capture) roles whenever an
    /// external change splits Console/Multimedia/Communications microphones.
    pub auto_sync_input_roles: bool,
    /// Show a brief non-focus-stealing toast when cycling devices via hotkey or middle-click.
    pub show_switch_osd: bool,
    /// When enabled, automatically unmutes the target playback device if it is muted on switch.
    pub unmute_on_switch: bool,
    /// Delay in milliseconds before committing a cycled device (`0` = switch immediately).
    pub cycle_delay_ms: u32,
    /// Ordered list of starred playback device IDs to cycle through.
    pub starred_devices: Vec<String>,
    /// Playback devices hidden from the main menu (`Shift+Click` to hide).
    pub hidden_devices: Vec<HiddenDevice>,
    /// Optional global hotkey that cycles starred devices (or toggles last 2).
    pub cycle_hotkey: Option<HotkeyConfig>,
    /// Block modifier + single-key hotkeys from reaching other apps/games.
    pub block_hotkey: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            update_check_on_startup: true,
            auto_sync_roles: true,
            auto_sync_input_roles: false,
            show_switch_osd: true,
            unmute_on_switch: false,
            cycle_delay_ms: DEFAULT_CYCLE_DELAY_MS,
            starred_devices: Vec::new(),
            hidden_devices: Vec::new(),
            cycle_hotkey: None,
            block_hotkey: false,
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
            let tmp_path = path.with_extension("json.tmp");
            if let Err(err) = std::fs::write(&tmp_path, json)
                .and_then(|_| std::fs::rename(&tmp_path, &path))
            {
                let _ = std::fs::remove_file(&tmp_path);
                log_line(&format!("settings: write failed: {err}"));
            }
        }
        Err(err) => log_line(&format!("settings: serialize failed: {err}")),
    }
}

fn store() -> &'static Mutex<AppSettings> {
    SETTINGS.get_or_init(|| Mutex::new(load_from_disk()))
}

fn read<R>(f: impl FnOnce(&AppSettings) -> R) -> R {
    let guard = store().lock().unwrap_or_else(|p| p.into_inner());
    f(&guard)
}

fn update<R>(f: impl FnOnce(&mut AppSettings) -> R) -> R {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    let out = f(&mut guard);
    save_to_disk(&guard);
    out
}

pub fn snapshot() -> AppSettings {
    read(Clone::clone)
}

macro_rules! bool_setting {
    ($get:ident, $set:ident, $field:ident) => {
        pub fn $get() -> bool {
            read(|s| s.$field)
        }
        pub fn $set(enabled: bool) {
            update(|s| s.$field = enabled);
        }
    };
}

bool_setting!(update_check_enabled, set_update_check_enabled, update_check_on_startup);
bool_setting!(auto_sync_roles_enabled, set_auto_sync_roles_enabled, auto_sync_roles);
bool_setting!(
    auto_sync_input_roles_enabled,
    set_auto_sync_input_roles_enabled,
    auto_sync_input_roles
);
bool_setting!(show_switch_osd_enabled, set_show_switch_osd_enabled, show_switch_osd);
bool_setting!(unmute_on_switch_enabled, set_unmute_on_switch_enabled, unmute_on_switch);

pub fn cycle_delay_ms() -> u32 {
    read(|s| s.cycle_delay_ms.min(MAX_CYCLE_DELAY_MS))
}

pub fn set_cycle_delay_ms(ms: u32) {
    update(|s| s.cycle_delay_ms = ms.min(MAX_CYCLE_DELAY_MS));
}

/// Format milliseconds as clean decimal seconds (e.g. `2500` -> `"2.5"`, `3000` -> `"3"`).
pub fn format_delay_secs(ms: u32) -> String {
    let clamped = ms.min(MAX_CYCLE_DELAY_MS);
    let (whole, rem) = (clamped / 1000, clamped % 1000);
    if rem == 0 {
        whole.to_string()
    } else {
        let frac = format!("{rem:03}");
        format!("{whole}.{}", frac.trim_end_matches('0'))
    }
}

/// Format milliseconds for menu labels (`"0s (instant)"` or `"2.5s"`).
pub fn format_delay_label(ms: u32) -> String {
    if ms == 0 {
        "0s (instant)".to_string()
    } else {
        format!("{}s", format_delay_secs(ms))
    }
}

/// Parse user-entered seconds (`"0"`, `"1.5"`, `"2.5s"`, etc.) into `0..=MAX_CYCLE_DELAY_MS`.
pub fn parse_delay_ms(input: &str) -> Option<u32> {
    let trimmed = input.trim().trim_end_matches(['s', 'S']).trim();
    if trimmed.is_empty() {
        return None;
    }
    let secs: f64 = trimmed.parse().ok()?;
    if !secs.is_finite() || secs < 0.0 || secs > (MAX_CYCLE_DELAY_MS as f64 / 1000.0) {
        return None;
    }
    Some(((secs * 1000.0).round() as u32).min(MAX_CYCLE_DELAY_MS))
}

pub fn cycle_hotkey() -> Option<HotkeyConfig> {
    read(|s| s.cycle_hotkey.clone())
}

pub fn set_cycle_hotkey(hotkey: Option<HotkeyConfig>) {
    update(|s| s.cycle_hotkey = hotkey);
}

pub fn block_hotkey_enabled() -> bool {
    read(|s| s.block_hotkey)
}

pub fn set_block_hotkey_enabled(enabled: bool) {
    update(|s| s.block_hotkey = enabled);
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
    star_order(settings, device_id).is_some()
}

pub fn star_order(settings: &AppSettings, device_id: &str) -> Option<usize> {
    settings
        .starred_devices
        .iter()
        .position(|id| id.eq_ignore_ascii_case(device_id))
}

pub fn is_hidden(settings: &AppSettings, device_id: &str) -> bool {
    settings
        .hidden_devices
        .iter()
        .any(|h| h.id.eq_ignore_ascii_case(device_id))
}

fn cycle_next(list: &[String], current: Option<&str>) -> Option<String> {
    if list.len() < 2 {
        return None;
    }
    if let Some(cur) = current {
        if let Some(pos) = list.iter().position(|id| id.eq_ignore_ascii_case(cur)) {
            return Some(list[(pos + 1) % list.len()].clone());
        }
    }
    Some(list[0].clone())
}

/// Build the ordered list of active device IDs that the cycler walks through.
pub fn build_cycle_order(
    active_ids: &[String],
    current_default_id: Option<&str>,
    previous_id: Option<&str>,
    settings: &AppSettings,
) -> Vec<String> {
    let find_active = |target: &str| -> Option<String> {
        active_ids
            .iter()
            .find(|id| id.eq_ignore_ascii_case(target))
            .cloned()
    };

    // 1. Starred device cycle (preserve the user's starred ordering).
    let active_starred: Vec<String> = settings
        .starred_devices
        .iter()
        .filter_map(|star| find_active(star))
        .collect();

    if active_starred.len() >= 2 {
        return active_starred;
    }

    // Exactly 1 active starred device: pair it with the current default (or previous/next visible).
    if active_starred.len() == 1 {
        let star = &active_starred[0];
        let active_other = |target: Option<&str>, require_visible: bool| {
            target
                .filter(|id| !require_visible || !is_hidden(settings, id))
                .and_then(find_active)
                .filter(|id| !id.eq_ignore_ascii_case(star))
        };
        let companion = active_other(current_default_id, false)
            .or_else(|| active_other(previous_id, true))
            .or_else(|| {
                active_ids
                    .iter()
                    .find(|id| !is_hidden(settings, id) && !id.eq_ignore_ascii_case(star))
                    .cloned()
            });
        if let Some(other) = companion {
            return vec![star.clone(), other];
        }
        return active_starred;
    }

    // 2. Fallback: toggle between current default and previous device if both are active & visible.
    if let (Some(cur), Some(prev)) = (current_default_id.and_then(find_active), previous_id) {
        if !cur.eq_ignore_ascii_case(prev) && !is_hidden(settings, prev) {
            if let Some(prev_active) = find_active(prev) {
                return vec![cur, prev_active];
            }
        }
    }

    // 3. Final fallback: all active visible devices.
    active_ids
        .iter()
        .filter(|id| !is_hidden(settings, id))
        .cloned()
        .collect()
}

/// Pick the next device ID to switch to when the user triggers the cycler
/// (global hotkey or middle-click).
pub fn pick_next_cycle_target(
    active_ids: &[String],
    current_default_id: Option<&str>,
    previous_id: Option<&str>,
    settings: &AppSettings,
) -> Option<String> {
    let order = build_cycle_order(active_ids, current_default_id, previous_id, settings);
    cycle_next(&order, current_default_id)
}

/// Convert a Windows virtual-key code into a clean display name.
pub fn vk_display_name(vk: u32) -> String {
    let static_name = match vk {
        0x20 => Some("Space"),
        0x09 => Some("Tab"),
        0x0D => Some("Enter"),
        0x13 => Some("Pause"),
        0x21 => Some("PgUp"),
        0x22 => Some("PgDn"),
        0x23 => Some("End"),
        0x24 => Some("Home"),
        0x25 => Some("Left"),
        0x26 => Some("Up"),
        0x27 => Some("Right"),
        0x28 => Some("Down"),
        0x2D => Some("Ins"),
        0x2E => Some("Del"),
        0x6A => Some("Num*"),
        0x6B => Some("Num+"),
        0x6D => Some("Num-"),
        0x6E => Some("Num."),
        0x6F => Some("Num/"),
        0x91 => Some("ScrollLock"),
        0xAD => Some("VolumeMute"),
        0xAE => Some("VolumeDown"),
        0xAF => Some("VolumeUp"),
        0xB0 => Some("MediaNext"),
        0xB1 => Some("MediaPrev"),
        0xB2 => Some("MediaStop"),
        0xB3 => Some("MediaPlay"),
        0xBA => Some(";"),
        0xBB => Some("="),
        0xBC => Some(","),
        0xBD => Some("-"),
        0xBE => Some("."),
        0xBF => Some("/"),
        0xC0 => Some("`"),
        0xDB => Some("["),
        0xDC => Some("\\"),
        0xDD => Some("]"),
        0xDE => Some("'"),
        _ => None,
    };
    if let Some(name) = static_name {
        return name.to_string();
    }
    match vk {
        0x30..=0x39 | 0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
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
            extra_vks: Vec::new(),
        };
        assert_eq!(hk.display_label(), "Ctrl+Alt+A");

        let f9 = HotkeyConfig {
            modifiers: 0,
            vk: 0x78, // F9
            extra_vks: Vec::new(),
        };
        assert_eq!(f9.display_label(), "F9");

        let chord = HotkeyConfig {
            modifiers: MOD_ALT_BIT,
            vk: 0xC0, // '`'
            extra_vks: vec![0x31, 0x32], // '1', '2'
        };
        assert_eq!(chord.display_label(), "Alt+`+1+2");
        assert!(chord.is_chord());

        // Legacy settings.json without extra_vks must deserialize cleanly.
        let legacy: HotkeyConfig =
            serde_json::from_str(r#"{"modifiers":1,"vk":192}"#).expect("legacy JSON");
        assert_eq!(legacy.modifiers, MOD_ALT_BIT);
        assert_eq!(legacy.vk, 0xC0);
        assert!(!legacy.is_chord());
        assert_eq!(legacy.display_label(), "Alt+`");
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

    #[test]
    fn star_order_pins_starred_devices_first_in_order() {
        let settings = AppSettings {
            starred_devices: vec!["d2".into(), "d1".into()],
            ..Default::default()
        };
        assert_eq!(star_order(&settings, "D2"), Some(0));
        assert_eq!(star_order(&settings, "d1"), Some(1));
        assert_eq!(star_order(&settings, "d3"), None);

        let mut devices = vec!["d0", "d1", "d2", "d3"];
        devices.sort_by_key(|id| match star_order(&settings, id) {
            Some(idx) => (0usize, idx),
            None => (1usize, 0usize),
        });
        assert_eq!(devices, vec!["d2", "d1", "d0", "d3"]);
    }

    #[test]
    fn delay_formatting_and_parsing_handles_bounds_and_decimals() {
        assert_eq!(format_delay_secs(0), "0");
        assert_eq!(format_delay_secs(2500), "2.5");
        assert_eq!(format_delay_secs(3000), "3");
        assert_eq!(format_delay_secs(1250), "1.25");

        assert_eq!(format_delay_label(0), "0s (instant)");
        assert_eq!(format_delay_label(2500), "2.5s");

        assert_eq!(parse_delay_ms("0"), Some(0));
        assert_eq!(parse_delay_ms(" 2.5 "), Some(2500));
        assert_eq!(parse_delay_ms("1.5s"), Some(1500));
        assert_eq!(parse_delay_ms("10"), Some(10_000));
        assert_eq!(parse_delay_ms("-1"), None);
        assert_eq!(parse_delay_ms("10.1"), None);
        assert_eq!(parse_delay_ms("abc"), None);
        assert_eq!(parse_delay_ms(""), None);
    }

    #[test]
    fn build_cycle_order_handles_single_star_and_two_device_toggle() {
        let active = vec!["a".into(), "b".into(), "c".into()];
        let one_star = AppSettings {
            starred_devices: vec!["b".into()],
            ..Default::default()
        };
        assert_eq!(
            build_cycle_order(&active, Some("c"), None, &one_star),
            vec!["b", "c"]
        );

        let no_star = AppSettings::default();
        assert_eq!(
            build_cycle_order(&active, Some("a"), Some("c"), &no_star),
            vec!["a", "c"]
        );
    }

    #[test]
    fn unmute_on_switch_defaults_to_false_and_deserializes() {
        assert!(!AppSettings::default().unmute_on_switch);

        let missing: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!missing.unmute_on_switch);

        let enabled: AppSettings = serde_json::from_str(r#"{"unmute_on_switch": true}"#).unwrap();
        assert!(enabled.unmute_on_switch);
    }

    #[test]
    fn hotkey_blocking_eligibility_matching_and_default() {
        let alt_backtick = HotkeyConfig {
            modifiers: MOD_ALT_BIT,
            vk: 0xDF,
            extra_vks: Vec::new(),
        };
        assert!(alt_backtick.supports_blocking());
        assert!(alt_backtick.matches_held_keys(&[0xA4, 0xDF]));
        assert!(!alt_backtick.matches_held_keys(&[0xA2, 0xA4, 0xDF]));
        assert!(!alt_backtick.matches_held_keys(&[0xA4, 0xDF, 0x09])); // extra Tab rejected
        assert!(!alt_backtick.matches_held_keys_with_mods(&[0xA4, 0xDF], MOD_CTRL_BIT));

        let f9 = HotkeyConfig {
            modifiers: 0,
            vk: 0x78,
            extra_vks: Vec::new(),
        };
        assert!(!f9.supports_blocking());

        let chord = HotkeyConfig {
            modifiers: MOD_ALT_BIT,
            vk: 0xDF,
            extra_vks: vec![0x31],
        };
        assert!(!chord.supports_blocking());
        assert!(chord.matches_held_keys(&[0xA4, 0xDF, 0x31]));
        assert!(!chord.matches_held_keys(&[0xA4, 0xDF]));
        assert!(!chord.matches_held_keys(&[0xA4, 0xDF, 0x31, 0x32]));

        assert!(!AppSettings::default().block_hotkey);
        let missing: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!missing.block_hotkey);
    }

    #[test]
    fn hotkey_hook_state_rejects_rollover_repeats_and_injected_mods() {
        const VK_TAB: u32 = 0x09;
        const VK_1: u32 = 0x31;
        const VK_2: u32 = 0x32;
        const VK_W: u32 = 0x57;
        const VK_LCTRL: u32 = 0xA2;
        const VK_LALT: u32 = 0xA4;
        const VK_BACKTICK: u32 = 0xDF;

        let alt_backtick = HotkeyConfig {
            modifiers: MOD_ALT_BIT,
            vk: VK_BACKTICK,
            extra_vks: Vec::new(),
        };

        // 1. Key rollover (` -> Alt -> Tab) must not trigger or swallow Tab.
        let mut hook = HotkeyHookState::new(alt_backtick.clone());
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, 0, |_| false),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_LALT, MOD_ALT_BIT, |k| k == VK_BACKTICK),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_TAB, MOD_ALT_BIT, |k| matches!(k, VK_BACKTICK | VK_LALT)),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(hook.on_key_up(VK_TAB), HookKeyEvent { trigger: false, swallow: false });
        assert_eq!(hook.on_key_up(VK_BACKTICK), HookKeyEvent { trigger: false, swallow: false });
        assert_eq!(hook.on_key_up(VK_LALT), HookKeyEvent { trigger: false, swallow: false });

        // 2. Ctrl+Alt+` then releasing Ctrl while holding ` must NOT fire on ` auto-repeat.
        let mut hook = HotkeyHookState::new(alt_backtick.clone());
        assert_eq!(
            hook.on_key_down(VK_LCTRL, MOD_CTRL_BIT, |_| false),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_LALT, MOD_CTRL_BIT | MOD_ALT_BIT, |k| k == VK_LCTRL),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, MOD_CTRL_BIT | MOD_ALT_BIT, |k| matches!(k, VK_LCTRL | VK_LALT)),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(hook.on_key_up(VK_LCTRL), HookKeyEvent { trigger: false, swallow: false });
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, MOD_ALT_BIT, |k| matches!(k, VK_LALT | VK_BACKTICK)),
            HookKeyEvent { trigger: false, swallow: false }
        );

        // 3. Externally held/injected Ctrl in live_mods prevents Alt+` from firing.
        let mut hook = HotkeyHookState::new(alt_backtick.clone());
        assert_eq!(
            hook.on_key_down(VK_LALT, MOD_CTRL_BIT | MOD_ALT_BIT, |_| false),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, MOD_CTRL_BIT | MOD_ALT_BIT, |k| k == VK_LALT),
            HookKeyEvent { trigger: false, swallow: false }
        );

        // 4. Swallowed ` survives stale-key pruning while Alt stays live, and won't double-trigger.
        let mut hook = HotkeyHookState::new(alt_backtick.clone());
        assert_eq!(
            hook.on_key_down(VK_LALT, MOD_ALT_BIT, |_| false),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, MOD_ALT_BIT, |k| k == VK_LALT),
            HookKeyEvent { trigger: true, swallow: true }
        );
        // Simulate OS reporting GetAsyncKeyState(VK_BACKTICK) == false because it was swallowed.
        assert_eq!(
            hook.on_key_down(VK_W, MOD_ALT_BIT, |k| k == VK_LALT),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(hook.on_key_up(VK_W), HookKeyEvent { trigger: false, swallow: false });
        // Auto-repeat of ` must still be swallowed and must NOT re-trigger.
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, MOD_ALT_BIT, |k| k == VK_LALT),
            HookKeyEvent { trigger: false, swallow: true }
        );
        assert_eq!(hook.on_key_up(VK_BACKTICK), HookKeyEvent { trigger: false, swallow: true });
        // Re-tapping ` while holding Alt triggers a second cycle.
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, MOD_ALT_BIT, |k| k == VK_LALT),
            HookKeyEvent { trigger: true, swallow: true }
        );
        assert_eq!(hook.on_key_up(VK_BACKTICK), HookKeyEvent { trigger: false, swallow: true });
        assert_eq!(hook.on_key_up(VK_LALT), HookKeyEvent { trigger: false, swallow: false });

        // 5. Missed key-up (e.g. UAC/lock screen) self-heals once Alt is no longer live.
        let mut hook = HotkeyHookState::new(alt_backtick);
        assert_eq!(
            hook.on_key_down(VK_LALT, MOD_ALT_BIT, |_| false),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, MOD_ALT_BIT, |k| k == VK_LALT),
            HookKeyEvent { trigger: true, swallow: true }
        );
        // Alt and ` released behind lock screen without hook seeing key-ups.
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, 0, |_| false),
            HookKeyEvent { trigger: false, swallow: false }
        );

        // 6. Multi-key chord (Alt+`+1) rejects extra keys and repeats on tapping 1.
        let chord = HotkeyConfig {
            modifiers: MOD_ALT_BIT,
            vk: VK_BACKTICK,
            extra_vks: vec![VK_1],
        };
        let mut hook = HotkeyHookState::new(chord);
        assert_eq!(
            hook.on_key_down(VK_LALT, MOD_ALT_BIT, |_| false),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_BACKTICK, MOD_ALT_BIT, |k| k == VK_LALT),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(
            hook.on_key_down(VK_1, MOD_ALT_BIT, |k| matches!(k, VK_LALT | VK_BACKTICK)),
            HookKeyEvent { trigger: true, swallow: true }
        );
        assert_eq!(
            hook.on_key_down(VK_2, MOD_ALT_BIT, |k| matches!(k, VK_LALT | VK_BACKTICK | VK_1)),
            HookKeyEvent { trigger: false, swallow: false }
        );
        assert_eq!(hook.on_key_up(VK_2), HookKeyEvent { trigger: false, swallow: false });
        assert_eq!(hook.on_key_up(VK_1), HookKeyEvent { trigger: false, swallow: true });
        assert_eq!(
            hook.on_key_down(VK_1, MOD_ALT_BIT, |k| matches!(k, VK_LALT | VK_BACKTICK)),
            HookKeyEvent { trigger: true, swallow: true }
        );
    }
}
