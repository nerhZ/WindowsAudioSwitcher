//! Windows Core Audio: enumerate active playback endpoints and switch the
//! system default for all three roles (Console / Multimedia / Communications)
//! at once.
//!
//! All Core Audio work runs directly on the main STA thread (which owns the
//! Win32 tray message loop), reusing a single `IMMDeviceEnumerator` with zero
//! background threads or idle polling.

#[cfg(target_os = "windows")]
mod policyconfig;

/// One active playback endpoint on the host.
#[derive(Debug, Clone)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub is_default_console: bool,
    pub is_default_multimedia: bool,
    pub is_default_communications: bool,
}

impl AudioDevice {
    /// True when this device holds all three role defaults (the app's contract).
    pub fn is_default(&self) -> bool {
        self.is_default_console && self.is_default_multimedia && self.is_default_communications
    }
}

#[cfg(target_os = "windows")]
pub use windows_impl::{list_devices, set_default, AudioEngine, ComGuard};

#[cfg(not(target_os = "windows"))]
pub struct AudioEngine;

#[cfg(not(target_os = "windows"))]
impl AudioEngine {
    pub fn new() -> Result<Self, String> {
        Err("Windows Audio Switcher requires Windows".to_string())
    }

    pub fn register_change_callback(
        &mut self,
        _on_change: impl Fn() + Send + Sync + 'static,
    ) -> Result<(), String> {
        Err("Windows Audio Switcher requires Windows".to_string())
    }

    pub fn default_device_info(&self) -> Option<(String, String)> {
        None
    }

    pub fn split_role_target(&self) -> Option<String> {
        None
    }

    pub fn split_input_role_target(&self) -> Option<String> {
        None
    }

    pub fn list_devices(&self) -> Result<Vec<AudioDevice>, String> {
        Err("Windows Audio Switcher requires Windows".to_string())
    }

    pub fn set_default(&self, _device_id: &str) -> Result<(), String> {
        Err("Windows Audio Switcher requires Windows".to_string())
    }

    pub fn set_default_input(&self, _device_id: &str) -> Result<(), String> {
        Err("Windows Audio Switcher requires Windows".to_string())
    }

    pub fn unmute_device(&self, _device_id: &str) -> Result<bool, String> {
        Err("Windows Audio Switcher requires Windows".to_string())
    }
}

#[cfg(not(target_os = "windows"))]
pub fn list_devices() -> Result<Vec<AudioDevice>, String> {
    Err("Windows Audio Switcher requires Windows".to_string())
}

#[cfg(not(target_os = "windows"))]
pub fn set_default(_device_id: &str) -> Result<(), String> {
    Err("Windows Audio Switcher requires Windows".to_string())
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::policyconfig;
    use super::AudioDevice;
    use std::ffi::c_void;
    use windows::core::{implement, Error as WinError, Result as CoreResult, PCWSTR, PWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, eMultimedia, eRender, EDataFlow, ERole, IMMDevice,
        IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
        MMDeviceEnumerator, DEVICE_STATE, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_APARTMENTTHREADED, STGM_READ,
    };

    // RPC_E_CHANGED_MODE: the thread is already in a different apartment.
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

    /// RAII guard for `CoInitializeEx` / `CoUninitialize`. Balances any
    /// successful init (`S_OK` or `S_FALSE`) with `CoUninitialize`, and skips
    /// `CoUninitialize` only when COM was already in another apartment
    /// (`RPC_E_CHANGED_MODE`).
    pub struct ComGuard {
        pub(crate) owns_init: bool,
    }

    impl ComGuard {
        pub fn new() -> Result<Self, String> {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr.is_ok() {
                // Both S_OK and S_FALSE (already initialized on this thread) increment
                // the COM init count and must be balanced by CoUninitialize.
                Ok(Self { owns_init: true })
            } else if hr.0 == RPC_E_CHANGED_MODE {
                Ok(Self { owns_init: false })
            } else {
                Err(format!("CoInitializeEx: {}", WinError::from_hresult(hr)))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.owns_init {
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Lightweight COM callback registered on the main STA thread to keep the
    /// tray tooltip synchronized with external default-device or rename events.
    /// Strictly filtered so irrelevant mic/volume/format events are ignored.
    #[implement(IMMNotificationClient)]
    struct TooltipNotificationClient {
        on_change: Box<dyn Fn() + Send + Sync>,
    }

    impl IMMNotificationClient_Impl for TooltipNotificationClient_Impl {
        fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> CoreResult<()> {
            (self.on_change)();
            Ok(())
        }

        fn OnDeviceAdded(&self, _id: &PCWSTR) -> CoreResult<()> {
            Ok(())
        }

        fn OnDeviceRemoved(&self, _id: &PCWSTR) -> CoreResult<()> {
            (self.on_change)();
            Ok(())
        }

        fn OnDefaultDeviceChanged(
            &self,
            flow: EDataFlow,
            role: ERole,
            _id: &PCWSTR,
        ) -> CoreResult<()> {
            if (flow == eRender || flow == eCapture)
                && (role == eConsole || role == eMultimedia || role == eCommunications)
            {
                (self.on_change)();
            }
            Ok(())
        }

        fn OnPropertyValueChanged(&self, _id: &PCWSTR, key: &PROPERTYKEY) -> CoreResult<()> {
            if *key == PKEY_Device_FriendlyName {
                (self.on_change)();
            }
            Ok(())
        }
    }

    /// Persistent Core Audio handle living on the main STA thread. Reuses a
    /// single `IMMDeviceEnumerator` across every menu open, switch, and tooltip
    /// refresh.
    pub struct AudioEngine {
        enumerator: IMMDeviceEnumerator,
        notification_client: Option<IMMNotificationClient>,
    }

    impl Drop for AudioEngine {
        fn drop(&mut self) {
            self.unregister_callback();
        }
    }

    impl AudioEngine {
        pub fn new() -> Result<Self, String> {
            let enumerator = create_enumerator()?;
            Ok(Self {
                enumerator,
                notification_client: None,
            })
        }

        fn unregister_callback(&mut self) {
            if let Some(client) = self.notification_client.take() {
                unsafe {
                    let _ = self.enumerator.UnregisterEndpointNotificationCallback(&client);
                }
            }
        }

        /// Register an STA notification callback (used to refresh the tray
        /// tooltip when the default render device changes externally).
        pub fn register_change_callback(
            &mut self,
            on_change: impl Fn() + Send + Sync + 'static,
        ) -> Result<(), String> {
            self.unregister_callback();
            let client: IMMNotificationClient = TooltipNotificationClient {
                on_change: Box::new(on_change),
            }
            .into();
            unsafe {
                self.enumerator
                    .RegisterEndpointNotificationCallback(&client)
            }
            .map_err(|err| format!("RegisterEndpointNotificationCallback: {err}"))?;
            self.notification_client = Some(client);
            Ok(())
        }

        /// Fast lookup of the current default render device's `(id, friendly_name)`.
        pub fn default_device_info(&self) -> Option<(String, String)> {
            let device =
                unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
            let id = device_id(&device).ok()?;
            Some((id, friendly_name(&device)))
        }

        /// If the three render roles currently point at different endpoints,
        /// returns the Multimedia (or Console) default ID to unify them onto;
        /// returns `None` when all roles already agree.
        pub fn split_role_target(&self) -> Option<String> {
            self.split_role_target_for(eRender)
        }

        /// If the three capture (input) roles currently point at different
        /// endpoints, returns the Multimedia (or Console) default ID to unify
        /// them onto; returns `None` when all roles already agree.
        pub fn split_input_role_target(&self) -> Option<String> {
            self.split_role_target_for(eCapture)
        }

        fn split_role_target_for(&self, flow: EDataFlow) -> Option<String> {
            let defaults = current_defaults(&self.enumerator, flow);
            let target = defaults.multimedia.as_deref().or(defaults.console.as_deref())?;
            (!defaults.all_match(target)).then(|| target.to_string())
        }

        pub fn list_devices(&self) -> Result<Vec<AudioDevice>, String> {
            let collection =
                unsafe { self.enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
                    .map_err(|err| format!("EnumAudioEndpoints: {err}"))?;
            let count =
                unsafe { collection.GetCount() }.map_err(|err| format!("GetCount: {err}"))?;

            let defaults = current_defaults(&self.enumerator, eRender);

            let mut devices = Vec::with_capacity(count as usize);
            for index in 0..count {
                let device = unsafe { collection.Item(index) }
                    .map_err(|err| format!("IMMDeviceCollection::Item({index}): {err}"))?;
                let id = device_id(&device)?;
                devices.push(AudioDevice {
                    is_default_console: is_id(&defaults.console, &id),
                    is_default_multimedia: is_id(&defaults.multimedia, &id),
                    is_default_communications: is_id(&defaults.communications, &id),
                    id,
                    name: friendly_name(&device),
                });
            }
            Ok(devices)
        }

        pub fn set_default(&self, device_id: &str) -> Result<(), String> {
            self.set_default_for_flow(eRender, device_id)
        }

        pub fn set_default_input(&self, device_id: &str) -> Result<(), String> {
            self.set_default_for_flow(eCapture, device_id)
        }

        /// Unmute an audio endpoint if it is currently muted. Returns `Ok(true)`
        /// if mute was cleared, or `Ok(false)` if the endpoint was already unmuted.
        pub fn unmute_device(&self, device_id: &str) -> Result<bool, String> {
            let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
            let device = unsafe { self.enumerator.GetDevice(PCWSTR(wide.as_ptr())) }
                .map_err(|err| format!("IMMDeviceEnumerator::GetDevice: {err}"))?;
            let volume: IAudioEndpointVolume = unsafe { device.Activate(CLSCTX_ALL, None) }
                .map_err(|err| format!("IMMDevice::Activate(IAudioEndpointVolume): {err}"))?;
            let muted = unsafe { volume.GetMute() }
                .map_err(|err| format!("IAudioEndpointVolume::GetMute: {err}"))?;
            if muted.as_bool() {
                unsafe { volume.SetMute(false, std::ptr::null()) }
                    .map_err(|err| format!("IAudioEndpointVolume::SetMute: {err}"))?;
                Ok(true)
            } else {
                Ok(false)
            }
        }

        fn set_default_for_flow(&self, flow: EDataFlow, device_id: &str) -> Result<(), String> {
            policyconfig::set_default_for_all_roles(device_id)
                .map_err(|err| format!("IPolicyConfig::SetDefaultEndpoint: {err}"))?;
            if current_defaults(&self.enumerator, flow).all_match(device_id) {
                Ok(())
            } else {
                Err("default endpoint roles diverged after switching".to_string())
            }
        }
    }

    fn create_enumerator() -> Result<IMMDeviceEnumerator, String> {
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|err| format!("CoCreateInstance(MMDeviceEnumerator): {err}"))
    }

    /// Owns a `PWSTR` allocated with `CoTaskMemAlloc` (`IMMDevice::GetId`).
    struct CoTaskString(PWSTR);

    impl CoTaskString {
        fn to_rust_string(&self) -> String {
            if self.0.is_null() {
                return String::new();
            }
            String::from_utf16_lossy(unsafe { self.0.as_wide() })
        }
    }

    impl Drop for CoTaskString {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0 .0 as *const c_void)) };
                self.0 = PWSTR::null();
            }
        }
    }

    fn device_id(device: &IMMDevice) -> Result<String, String> {
        let raw = CoTaskString(
            unsafe { device.GetId() }.map_err(|err| format!("IMMDevice::GetId: {err}"))?,
        );
        Ok(raw.to_rust_string())
    }

    fn friendly_name(device: &IMMDevice) -> String {
        let read = || -> windows::core::Result<String> {
            let store = unsafe { device.OpenPropertyStore(STGM_READ) }?;
            let value = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }?;
            Ok(value.to_string())
        };
        read().unwrap_or_else(|_| "(unnamed device)".to_string())
    }

    fn is_id(current: &Option<String>, id: &str) -> bool {
        current
            .as_deref()
            .map(|default| default.eq_ignore_ascii_case(id))
            .unwrap_or(false)
    }

    struct RoleDefaults {
        console: Option<String>,
        multimedia: Option<String>,
        communications: Option<String>,
    }

    impl RoleDefaults {
        fn all_match(&self, id: &str) -> bool {
            is_id(&self.console, id)
                && is_id(&self.multimedia, id)
                && is_id(&self.communications, id)
        }
    }

    fn current_defaults(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> RoleDefaults {
        fn one(enumerator: &IMMDeviceEnumerator, flow: EDataFlow, role: ERole) -> Option<String> {
            let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, role) }.ok()?;
            device_id(&device).ok()
        }
        RoleDefaults {
            console: one(enumerator, flow, eConsole),
            multimedia: one(enumerator, flow, eMultimedia),
            communications: one(enumerator, flow, eCommunications),
        }
    }

    /// One-shot enumeration helper (initializes COM if needed).
    pub fn list_devices() -> Result<Vec<AudioDevice>, String> {
        let _com = ComGuard::new()?;
        AudioEngine::new()?.list_devices()
    }

    /// One-shot role switch helper (initializes COM if needed).
    pub fn set_default(device_id: &str) -> Result<(), String> {
        let _com = ComGuard::new()?;
        AudioEngine::new()?.set_default(device_id)
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    #[test]
    fn com_guard_reuses_existing_apartment() {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        assert!(hr.is_ok(), "test setup: STA init failed");

        let guard = ComGuard::new().expect("apartment init must reuse existing apartment");
        assert!(
            guard.owns_init,
            "guard must balance its own S_FALSE init with CoUninitialize"
        );
        drop(guard);

        unsafe { CoUninitialize() };
    }

    #[test]
    fn enumerates_active_render_endpoints() {
        let devices = list_devices().expect("should enumerate endpoints");
        assert!(
            !devices.is_empty(),
            "expected at least one playback device"
        );
        assert!(
            devices.iter().any(|d| !d.name.is_empty()),
            "names should be readable"
        );
    }

    #[test]
    fn exactly_one_multimedia_default() {
        let devices = list_devices().unwrap();
        let count = devices.iter().filter(|d| d.is_default_multimedia).count();
        assert_eq!(
            count, 1,
            "exactly one device should be the multimedia default"
        );
    }

    #[test]
    fn unmute_unknown_device_returns_error() {
        let _com = ComGuard::new().unwrap();
        let engine = AudioEngine::new().unwrap();
        assert!(engine.unmute_device("nonexistent-device-id").is_err());
    }

    /// Idempotent no-op switch: re-asserts the current default across all three
    /// roles. Marked `#[ignore]` so `cargo test` is safe on machines with active
    /// audio; run with `cargo test -- --ignored` to verify `IPolicyConfig`.
    #[test]
    #[ignore]
    fn policy_config_switch_is_idempotent() {
        let devices = list_devices().unwrap();
        let current = devices
            .iter()
            .find(|d| d.is_default_multimedia)
            .expect("a multimedia default exists");
        set_default(&current.id).expect("re-asserting the current default should succeed");
        let after = list_devices().unwrap();
        assert!(
            after
                .iter()
                .any(|d| d.id == current.id && d.is_default()),
            "device should still hold all three role defaults"
        );
    }

    #[test]
    #[ignore]
    fn unmute_default_device_succeeds() {
        let devices = list_devices().unwrap();
        let current = devices
            .iter()
            .find(|d| d.is_default_multimedia)
            .expect("a multimedia default exists");
        let _com = ComGuard::new().unwrap();
        let engine = AudioEngine::new().unwrap();
        engine
            .unmute_device(&current.id)
            .expect("unmute_device should succeed on an active default endpoint");
    }
}
