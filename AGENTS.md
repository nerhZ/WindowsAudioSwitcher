# Windows Audio Switcher

Pure-Rust native Win32 tray app. Switches every Windows audio default role
(Console / Multimedia / Communications) at once. No webview, no JS runtime, no
main window - just a hidden Win32 tray window, an on-demand native context menu,
and native custom-painted modal dialogs (Settings window, hotkey capture,
favourites/cycle-delay editors, hide-devices checklist).

## Commands (run from repo root)
- Build / lint: `cargo build`, `cargo build --release`, `cargo clippy`
- Tests: `cargo test` (safe to run anytime - the real audio-switching test is
  `#[ignore]` and only runs with `cargo test -- --ignored`).
- Release bundle: `scripts/build.ps1` (builds `--release`, packages via NSIS
  `installer/installer.nsi`, and signs with `tools/signer` using
  `~/.tauri/audioswitch.key`).

## Windows-only, but must stay cross-compilable
All platform code is `#[cfg(target_os = "windows")]` with stubs for other
platforms (`main.rs`, `tray.rs`, `hotkey.rs`, `settings_ui.rs`, `audio/mod.rs`,
`autostart.rs`, `updater.rs`, `log.rs`). Keep the stubs compiling.

## Diagnostics & Settings (release has no console)
- `log::log_line()` appends (mutex-guarded) to
  `%LOCALAPPDATA%\com.audioswitch.app\app.log` (rotates at 256 KiB to
  `app.log.old`).
- `settings.json` in the same dir (cached in memory, auto-migrated from legacy
  `settings.txt`) stores `update_check_on_startup`, `auto_sync_roles`,
  `starred_devices`, `hidden_devices` (`{ id, name }`), and `cycle_hotkey`
  (`{ modifiers, vk }`).

## Architecture (single STA main thread, 0 idle wakeups)
- `src/tray.rs`: Hidden top-level Win32 window (`WindowsAudioSwitcherTrayWnd` -
  NOT `HWND_MESSAGE`, so it receives `TaskbarCreated` and `WM_SETTINGCHANGE`
  broadcasts). Handles `Shell_NotifyIconW`, retries registration on early logon
  before Explorer starts, refreshes menu themes live on `ImmersiveColorSet`,
  registers the global cycle hotkey (`RegisterHotKey`), and builds the native
  `HMENU` on demand when clicked (devices at top, `Ctrl+Click` favourites,
  `Shift+Click` hides, `Settings…` window + `Quit`).
- `src/tray.rs` clamps the menu anchor to `MONITORINFO.rcWork` (`TPM_BOTTOMALIGN`
  / `TPM_TOPALIGN`) before calling `TrackPopupMenuEx`, so the popup never
  overlaps the taskbar and never flickers. Escape `&` to `&&` in menu labels.
- `src/settings_ui.rs`: Native custom-painted modal Settings window with
  instant-apply toggles, cycle hotkey/favourites/delay editors, unified Hide
  devices checkbox checklist, sound/mixer shortcuts, update check, keyboard
  navigation, and deferred tray side effects returned via `SettingsOutcome`.
- `src/hotkey.rs`: Tiny native Win32 dark/light-aware modal dialogs and shared
  GDI/DPI/theme painting helpers to capture a custom keybind (Esc cancels,
  Backspace/Delete clears), edit favourites, and set the cycle delay.
- `src/audio/`: Runs directly on the main STA thread (`AudioEngine` holds one
  persistent `IMMDeviceEnumerator`, `IPolicyConfig` vtable call, and a tightly
  filtered STA `IMMNotificationClient` that only posts `WM_UPDATE_TOOLTIP`). No
  background polling threads.

## Autostart (`src/autostart.rs`)
Uses a per-user Windows Scheduled Task (`LogonTrigger` scoped to the current
user's SID, `LeastPrivilege`, no admin required) via COM `ITaskService`. This
bypasses Windows Explorer's ~10s `HKCU\...\Run` startup delay.
- Task XML sets `<Priority>5</Priority>` (Normal, overriding Task Scheduler's
  default Below Normal `7`), `<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>`,
  `<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>`, and
  `<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>`.
- `sync_on_startup()` migrates any legacy `HKCU\...\Run` entry from earlier
  Tauri builds and refreshes stale exe paths.

## Updates & Releases (`src/updater.rs`, `tools/signer/`, `.github/workflows/release.yml`)
- `Cargo.toml` version is the source of truth; CI rewrites it from the git tag
  (`v2.0.0` -> `2.0.0`). No manual bump.
- Uses Windows native `WinHTTP` + `minisign-verify`, preserving the exact
  `latest.json` + base64 minisign `.sig` format from v1.0.x so existing installs
  upgrade seamlessly. Cleans up stale `%TEMP%\Windows-Audio-Switcher-*-setup.exe`
  installers on startup and supports on-demand checks from the tray menu.
- `tools/signer` is a standalone Rust CLI (not in the main app's dependency tree)
  that signs release artifacts using `TAURI_SIGNING_PRIVATE_KEY` +
  `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
- GitHub sanitizes spaces in asset names (spaces -> dots): release asset names
  and updater manifest URLs use hyphens (`Windows-Audio-Switcher_<ver>_x64-setup.exe`).
- Tags containing a hyphen become GitHub pre-releases and never reach stable
  installs via `/releases/latest`.
