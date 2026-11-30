# Windows Audio Switcher

A pure-Rust native Win32 tray app that sets any audio device as the default for
Console, Multimedia, and Communications all at once - so Discord, games, and
the rest of Windows follow the same device instead of splitting across outputs.

Left or right click the tray icon, pick a device, done. Installed copies
auto-update from GitHub Releases.

![Image of running tray application, with context menu](screenshots/image.png)

## Why was it built?

I frequently switch between wireless earbuds, headphones and speakers as my output device - and Windows' native audio switcher only switches the default device, not the default communication device. This leads to an issue where Discord doesn't switch, leading to changing the device on Windows, then navigating into Discord's settings and switching that as well. It can also cause problems for games that have voice chat capabilities, and is very annoying to constantly workaround.

## App Features

### Ultra-Lightweight Native Win32
- **~370 KB** single native binary and **~1.9 MB** RAM in Task Manager (zero WebView, zero JS runtime, zero background polling threads, **0 idle wakeups/sec**).
- **On-demand fresh device menu**: queries Windows Core Audio directly when clicked, so newly plugged/unplugged USB/Bluetooth devices, renamed devices, and external default changes are always reflected instantly without polling.
- **Native work-area positioning & dark mode**: anchors the menu cleanly above the taskbar via `TrackPopupMenuEx` (no overlap, no flicker) and follows Windows Light/Dark theme.
- **Instant logon autostart**: uses a per-user Windows Scheduled Task (Normal priority, no admin required) to bypass Explorer's ~10s `HKCU\...\Run` startup delay.

## Codebase

### Tech-stack
Pure Rust + Win32 (`windows` crate):
- `Shell_NotifyIconW` + `TrackPopupMenuEx` for the tray icon and on-demand context menu
- Core Audio (`IMMDeviceEnumerator` + `IPolicyConfig`) on a single STA main thread
- COM Task Scheduler (`ITaskService`) for fast per-user logon autostart
- Native `WinHTTP` + `minisign-verify` for signed auto-updates from GitHub Releases

### Building
```powershell
cargo build --release   # outputs target/release/windows-audio-switcher.exe (~370 KB)
cargo test              # runs unit & Core Audio enumeration tests
scripts/build.ps1       # builds release binary, NSIS installer, and .sig
```

### Versioning
The repo pins `version = "1.0.0"` in `Cargo.toml`; release versions come from the git tag instead. Tag `v1.0.7`, the release workflow builds and publishes `1.0.7`, and installed copies auto-update.

## Credits

App icon by [upnow-graphic](https://www.flaticon.com/authors/upnow-graphic) on Flaticon.
