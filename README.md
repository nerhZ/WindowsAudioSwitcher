# Windows Audio Switcher

A pure-Rust native Win32 tray app that makes Windows switch every audio default role (Console, Multimedia, and Communications) together automatically. Just keep it running in the background and your regular Windows audio switcher (taskbar volume flyout, Sound Settings, or Bluetooth auto-connect) will switch all roles at once so Discord, games, and Windows never split across outputs - no need to even touch the tray icon.

Prefer a faster switch? Left or right click the tray icon, middle-click to toggle, or bind a custom global hotkey to cycle through your starred devices. Installed copies auto-update from GitHub Releases.

![Image of running application, with tray context menu](screenshots/tray-menu.png)

![Windows Audio Switcher Settings window](screenshots/settings.png)

Preview of device cycler through hotkey, with timed notification for confirming change (or switching again before switch takes place).

![Image of device cycler](screenshots/image.png)
## Why was it built?

I frequently switch between wireless earbuds, headphones and speakers as my output device - and Windows' native audio switcher only switches the default device, not the default communication device. This leads to an issue where Discord doesn't switch, leading to changing the device on Windows, then navigating into Discord's settings and switching that as well. It can also cause problems for games that have voice chat capabilities, and is very annoying to constantly workaround.

## App Features

### Ultra-Lightweight Native Win32
- **~430 KB** single native binary and **~1.9 MB** RAM in Task Manager (zero WebView, zero JS runtime, zero background polling threads, **0 idle wakeups/sec**).
- **On-demand fresh device menu**: queries Windows Core Audio directly when clicked, so newly plugged/unplugged USB/Bluetooth devices, renamed devices, and external default changes are always reflected instantly.
- **Active device tooltip**: hover the tray icon to see the current playback device (stays synced via STA `IMMNotificationClient` with zero polling).
- **Favourite device cycler & customizable global hotkey**: favourite as many devices as you want (`Ctrl+Click` any device or use **Settings → Favourite devices**), then press your custom global hotkey (set via **Settings → Cycle hotkey**) or **middle-click** the tray icon to silently cycle through them, even inside fullscreen games. Falls back to toggling your last two devices when fewer than two are favourited.
- **Auto-sync split roles (works with Windows' built-in audio switcher too)**: no need to even touch the tray icon - switch audio from Windows' regular volume flyout, Sound Settings, or via Bluetooth auto-connect, and the app automatically syncs Console, Multimedia, and Communications to match so Discord and games follow every time (toggleable in **Settings → Auto-sync split roles**).
- **Hide noisy endpoints**: `Shift+Click` any device (like unused monitor HDMI audio) to hide it, or use **Settings → Hide devices** to checkbox-toggle visibility for every known device (including disconnected hidden ones).
- **Native work-area positioning & live Light/Dark mode**: anchors cleanly above/below the taskbar via `TrackPopupMenuEx` (no overlap, no flicker) and updates live when Windows switches themes.
- **Instant logon autostart**: uses a per-user Windows Scheduled Task (Normal priority, no admin required) to bypass Explorer's ~10s `HKCU\...\Run` startup delay.

## Codebase

### Tech-stack
Pure Rust + Win32 (`windows` crate):
- `Shell_NotifyIconW` + `TrackPopupMenuEx` + `RegisterHotKey` for the tray icon, on-demand context menu, and global hotkey cycler
- Core Audio (`IMMDeviceEnumerator` + `IPolicyConfig` + STA `IMMNotificationClient`) on a single STA main thread
- COM Task Scheduler (`ITaskService`) for fast per-user logon autostart
- Native `WinHTTP` + `minisign-verify` for signed auto-updates from GitHub Releases

### Building
```powershell
cargo build --release   # outputs target/release/windows-audio-switcher.exe
cargo test              # runs unit & Core Audio enumeration tests
scripts/build.ps1       # builds release binary, NSIS installer, and .sig
```

### Versioning
The repo pins `version = "1.0.0"` in `Cargo.toml`; release versions come from the git tag instead. Tag `v2.0.0`, the release workflow builds and publishes `2.0.0`, and installed copies auto-update.

## Credits

App icon by [upnow-graphic](https://www.flaticon.com/authors/upnow-graphic) on Flaticon.
