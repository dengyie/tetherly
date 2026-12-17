// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Media control policy, battery and media state.

use super::*;
use crate::events::UiEvent;
use crate::store::{
    save_battery_policy, save_media_policy, BatteryPolicy, MediaControlPolicy, TargetSelector,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tetherly_core::{
    BatteryStateFrame, BatteryValidator, CoreError, DeviceId, MediaCommand, MediaCommandFrame,
    MediaStateFrame, MediaValidator, PlaybackState,
};
use tracing::debug;

/// OS audio volume/mute state read back after executing a platform media command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaVolumeReadback {
    pub volume_percent: u8,
    pub muted: bool,
}

/// Platform abstraction for executing inbound media control commands on the
/// desktop OS. Headless/test nodes install [`NoopMediaExecutor`] or a mock so
/// tests never mutate host volume or emit global media key events.
pub trait MediaExecutor: Send + Sync {
    /// Whether `execute` performs synchronous OS IPC (WASAPI/CoreAudio/SendInput)
    /// and should run on `spawn_blocking` when called inside a Tokio runtime.
    fn may_block(&self) -> bool {
        false
    }

    /// Apply `command` locally and return any authoritative OS volume/mute
    /// readback when supported.
    fn execute(
        &self,
        command: &MediaCommand,
        snapshot: &MediaStateFrame,
    ) -> Result<Option<MediaVolumeReadback>, String>;
}

/// No-op [`MediaExecutor`] for headless tests and sandboxed CI runners.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopMediaExecutor;

impl MediaExecutor for NoopMediaExecutor {
    fn execute(
        &self,
        _command: &MediaCommand,
        _snapshot: &MediaStateFrame,
    ) -> Result<Option<MediaVolumeReadback>, String> {
        Ok(None)
    }
}

/// Production desktop [`MediaExecutor`] dispatching OS media keys and system
/// volume/mute controls on Windows, macOS, and logged stubs on Linux/other.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlatformMediaExecutor;

impl MediaExecutor for PlatformMediaExecutor {
    fn may_block(&self) -> bool {
        cfg!(any(windows, target_os = "macos"))
    }

    fn execute(
        &self,
        command: &MediaCommand,
        snapshot: &MediaStateFrame,
    ) -> Result<Option<MediaVolumeReadback>, String> {
        #[cfg(windows)]
        {
            win_media::execute_media_command(command, snapshot)
        }
        #[cfg(target_os = "macos")]
        {
            mac_media::execute_media_command(command, snapshot)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            debug!(
                command = command.as_label(),
                volume_percent = snapshot.volume_percent,
                muted = snapshot.muted,
                "linux/other media executor stub applied command"
            );
            Ok(Some(MediaVolumeReadback {
                volume_percent: snapshot.volume_percent,
                muted: snapshot.muted,
            }))
        }
    }
}

#[cfg(windows)]
mod win_media {
    use super::MediaVolumeReadback;
    use tetherly_core::{MediaCommand, MediaStateFrame};
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
        VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
    };

    struct ComInitGuard {
        should_uninit: bool,
    }

    impl ComInitGuard {
        fn init_mta() -> Result<Self, String> {
            // SAFETY: Initializes COM MTA on this blocking worker thread.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(format!("CoInitializeEx failed: {:?}", hr))
            }
        }
    }

    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Pairs with a successful `CoInitializeEx` on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn send_media_vk(vk: VIRTUAL_KEY) -> Result<(), String> {
        let down = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_EXTENDEDKEY,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let up = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let mut inputs = [down, up];
        // SAFETY: `inputs` is a stack array of 2 properly initialized `INPUT` structs.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_mut_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent == 0 {
            Err(format!("SendInput for media VK {vk} returned 0 events"))
        } else {
            Ok(())
        }
    }

    fn with_endpoint_volume<F, T>(f: F) -> Result<T, String>
    where
        F: FnOnce(&IAudioEndpointVolume) -> Result<T, windows::core::Error>,
    {
        let _com = ComInitGuard::init_mta()?;
        // SAFETY: COM MTA is initialized on this thread and output pointers are valid.
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|e| format!("MMDeviceEnumerator create failed: {e}"))?;
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;
        let endpoint: IAudioEndpointVolume = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| format!("Activate IAudioEndpointVolume failed: {e}"))?;
        f(&endpoint).map_err(|e| format!("IAudioEndpointVolume call failed: {e}"))
    }

    fn read_endpoint_state(endpoint: &IAudioEndpointVolume) -> MediaVolumeReadback {
        let scalar = unsafe { endpoint.GetMasterVolumeLevelScalar() }.unwrap_or(0.7);
        let muted = unsafe { endpoint.GetMute() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        MediaVolumeReadback {
            volume_percent: (scalar.clamp(0.0, 1.0) * 100.0).round() as u8,
            muted,
        }
    }

    pub(super) fn execute_media_command(
        command: &MediaCommand,
        snapshot: &MediaStateFrame,
    ) -> Result<Option<MediaVolumeReadback>, String> {
        match command {
            MediaCommand::Play | MediaCommand::Pause | MediaCommand::PlayPause => {
                send_media_vk(VK_MEDIA_PLAY_PAUSE)?;
                Ok(None)
            }
            MediaCommand::Stop => {
                send_media_vk(VK_MEDIA_STOP)?;
                Ok(None)
            }
            MediaCommand::Next => {
                send_media_vk(VK_MEDIA_NEXT_TRACK)?;
                Ok(None)
            }
            MediaCommand::Previous => {
                send_media_vk(VK_MEDIA_PREV_TRACK)?;
                Ok(None)
            }
            MediaCommand::Seek { .. } => Ok(None),
            MediaCommand::SetVolume { volume_percent } => {
                let scalar = ((*volume_percent).min(100) as f32) / 100.0;
                match with_endpoint_volume(|endpoint| {
                    unsafe { endpoint.SetMasterVolumeLevelScalar(scalar, std::ptr::null()) }?;
                    if *volume_percent > 0 {
                        let _ = unsafe { endpoint.SetMute(false, std::ptr::null()) };
                    }
                    Ok(read_endpoint_state(endpoint))
                }) {
                    Ok(rb) => Ok(Some(rb)),
                    Err(err) => {
                        tracing::debug!(%err, "WASAPI endpoint unavailable; falling back to volume VK step");
                        if *volume_percent > snapshot.volume_percent {
                            let _ = send_media_vk(VK_VOLUME_UP);
                        } else if *volume_percent < snapshot.volume_percent {
                            let _ = send_media_vk(VK_VOLUME_DOWN);
                        }
                        Ok(None)
                    }
                }
            }
            MediaCommand::ToggleMute => {
                match with_endpoint_volume(|endpoint| {
                    let cur = unsafe { endpoint.GetMute() }?.as_bool();
                    unsafe { endpoint.SetMute(!cur, std::ptr::null()) }?;
                    Ok(read_endpoint_state(endpoint))
                }) {
                    Ok(rb) => Ok(Some(rb)),
                    Err(err) => {
                        tracing::debug!(%err, "WASAPI endpoint unavailable; falling back to VK_VOLUME_MUTE");
                        send_media_vk(VK_VOLUME_MUTE)?;
                        Ok(None)
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod mac_media {
    use super::MediaVolumeReadback;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, ClassType};
    use objc2_app_kit::NSEvent;
    use objc2_core_graphics::{CGEvent, CGEventTapLocation};
    use objc2_foundation::NSPoint;
    use std::ffi::c_void;
    use std::ptr::null;
    use tetherly_core::{MediaCommand, MediaStateFrame};

    const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
    const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = u32::from_be_bytes(*b"dOut");
    const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
    const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: u32 = u32::from_be_bytes(*b"outp");
    const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
    const K_AUDIO_DEVICE_PROPERTY_VOLUME_SCALAR: u32 = u32::from_be_bytes(*b"volm");
    const K_AUDIO_DEVICE_PROPERTY_MUTE: u32 = u32::from_be_bytes(*b"mute");

    const NX_KEYTYPE_MUTE: u32 = 7;
    const NX_KEYTYPE_PLAY: u32 = 16;
    const NX_KEYTYPE_NEXT: u32 = 17;
    const NX_KEYTYPE_PREVIOUS: u32 = 18;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioObjectPropertyAddress {
        m_selector: u32,
        m_scope: u32,
        m_element: u32,
    }

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyData(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> i32;
        fn AudioObjectSetPropertyData(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            in_data_size: u32,
            in_data: *const c_void,
        ) -> i32;
        fn AudioObjectIsPropertySettable(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            out_is_settable: *mut u8,
        ) -> i32;
    }

    fn default_output_device() -> Result<u32, String> {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut dev_id: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                0,
                null(),
                &mut size,
                (&mut dev_id as *mut u32).cast(),
            )
        };
        if status != 0 || dev_id == 0 {
            Err(format!(
                "CoreAudio default output device unavailable (status={status})"
            ))
        } else {
            Ok(dev_id)
        }
    }

    fn read_mute(dev_id: u32) -> Option<bool> {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_DEVICE_PROPERTY_MUTE,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut muted: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                dev_id,
                &addr,
                0,
                null(),
                &mut size,
                (&mut muted as *mut u32).cast(),
            )
        };
        if status == 0 {
            Some(muted != 0)
        } else {
            None
        }
    }

    fn set_mute(dev_id: u32, muted: bool) -> bool {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_DEVICE_PROPERTY_MUTE,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut settable: u8 = 0;
        if unsafe { AudioObjectIsPropertySettable(dev_id, &addr, &mut settable) } != 0
            || settable == 0
        {
            return false;
        }
        let val: u32 = u32::from(muted);
        let status = unsafe {
            AudioObjectSetPropertyData(
                dev_id,
                &addr,
                0,
                null(),
                std::mem::size_of::<u32>() as u32,
                (&val as *const u32).cast(),
            )
        };
        status == 0
    }

    fn read_volume_scalar(dev_id: u32) -> Option<f32> {
        for elem in [0u32, 1u32, 2u32] {
            let addr = AudioObjectPropertyAddress {
                m_selector: K_AUDIO_DEVICE_PROPERTY_VOLUME_SCALAR,
                m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
                m_element: elem,
            };
            let mut val: f32 = 0.0;
            let mut size = std::mem::size_of::<f32>() as u32;
            let status = unsafe {
                AudioObjectGetPropertyData(
                    dev_id,
                    &addr,
                    0,
                    null(),
                    &mut size,
                    (&mut val as *mut f32).cast(),
                )
            };
            if status == 0 {
                return Some(val.clamp(0.0, 1.0));
            }
        }
        None
    }

    fn set_volume_scalar(dev_id: u32, scalar: f32) -> bool {
        let scalar = scalar.clamp(0.0, 1.0);
        let master = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_DEVICE_PROPERTY_VOLUME_SCALAR,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut settable: u8 = 0;
        if unsafe { AudioObjectIsPropertySettable(dev_id, &master, &mut settable) } == 0
            && settable != 0
            && unsafe {
                AudioObjectSetPropertyData(
                    dev_id,
                    &master,
                    0,
                    null(),
                    std::mem::size_of::<f32>() as u32,
                    (&scalar as *const f32).cast(),
                )
            } == 0
        {
            return true;
        }
        let mut wrote_any = false;
        for ch in [1u32, 2u32] {
            let addr = AudioObjectPropertyAddress {
                m_selector: K_AUDIO_DEVICE_PROPERTY_VOLUME_SCALAR,
                m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
                m_element: ch,
            };
            let mut ch_settable: u8 = 0;
            if unsafe { AudioObjectIsPropertySettable(dev_id, &addr, &mut ch_settable) } == 0
                && ch_settable != 0
                && unsafe {
                    AudioObjectSetPropertyData(
                        dev_id,
                        &addr,
                        0,
                        null(),
                        std::mem::size_of::<f32>() as u32,
                        (&scalar as *const f32).cast(),
                    )
                } == 0
            {
                wrote_any = true;
            }
        }
        wrote_any
    }

    fn post_nx_media_key(nx_key_id: u32) -> Result<(), String> {
        autoreleasepool(|_| {
            for down in [true, false] {
                let flags: usize = if down { 0x0a00 } else { 0x0b00 };
                let data1: isize = ((nx_key_id as isize) << 16) | (flags as isize);
                let loc = NSPoint::new(0.0, 0.0);
                let ctx: Option<&AnyObject> = None;
                let ev: Option<Retained<NSEvent>> = unsafe {
                    msg_send![
                        NSEvent::class(),
                        otherEventWithType: 14usize,
                        location: loc,
                        modifierFlags: flags,
                        timestamp: 0.0f64,
                        windowNumber: 0isize,
                        context: ctx,
                        subtype: 8i16,
                        data1: data1,
                        data2: -1isize
                    ]
                };
                let Some(ev) = ev else {
                    return Err("failed to construct NSEvent media key".to_string());
                };
                let Some(cg) = ev.CGEvent() else {
                    return Err("NSEvent missing CGEvent for media key".to_string());
                };
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&cg));
            }
            Ok(())
        })
    }

    pub(super) fn execute_media_command(
        command: &MediaCommand,
        snapshot: &MediaStateFrame,
    ) -> Result<Option<MediaVolumeReadback>, String> {
        match command {
            MediaCommand::Play | MediaCommand::Pause | MediaCommand::PlayPause => {
                post_nx_media_key(NX_KEYTYPE_PLAY)?;
                Ok(None)
            }
            MediaCommand::Next => {
                post_nx_media_key(NX_KEYTYPE_NEXT)?;
                Ok(None)
            }
            MediaCommand::Previous => {
                post_nx_media_key(NX_KEYTYPE_PREVIOUS)?;
                Ok(None)
            }
            MediaCommand::Stop | MediaCommand::Seek { .. } => Ok(None),
            MediaCommand::SetVolume { volume_percent } => {
                let dev_id = match default_output_device() {
                    Ok(id) => id,
                    Err(err) => {
                        tracing::debug!(%err, "CoreAudio output unavailable for SetVolume");
                        return Ok(None);
                    }
                };
                let scalar = ((*volume_percent).min(100) as f32) / 100.0;
                if set_volume_scalar(dev_id, scalar) && *volume_percent > 0 {
                    let _ = set_mute(dev_id, false);
                }
                let actual_vol = read_volume_scalar(dev_id)
                    .map(|v| (v.clamp(0.0, 1.0) * 100.0).round() as u8)
                    .unwrap_or(snapshot.volume_percent);
                let actual_mute = read_mute(dev_id).unwrap_or(snapshot.muted);
                Ok(Some(MediaVolumeReadback {
                    volume_percent: actual_vol,
                    muted: actual_mute,
                }))
            }
            MediaCommand::ToggleMute => {
                let dev_id = match default_output_device() {
                    Ok(id) => id,
                    Err(_) => {
                        post_nx_media_key(NX_KEYTYPE_MUTE)?;
                        return Ok(None);
                    }
                };
                let cur_mute = read_mute(dev_id).unwrap_or(!snapshot.muted);
                let target_mute = !cur_mute;
                if !set_mute(dev_id, target_mute) {
                    post_nx_media_key(NX_KEYTYPE_MUTE)?;
                    return Ok(None);
                }
                let actual_vol = read_volume_scalar(dev_id)
                    .map(|v| (v.clamp(0.0, 1.0) * 100.0).round() as u8)
                    .unwrap_or(snapshot.volume_percent);
                let actual_mute = read_mute(dev_id).unwrap_or(target_mute);
                Ok(Some(MediaVolumeReadback {
                    volume_percent: actual_vol,
                    muted: actual_mute,
                }))
            }
        }
    }
}

/// Single target dispatch outcome for multi-peer media command.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeerMediaCommandSendItem {
    pub peer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Single peer media command send result.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaCommandSendResult {
    pub ok: bool,
    pub id: String,
    pub peer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_alias: Option<String>,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_player: Option<String>,
    pub timestamp_ms: u64,
}

/// Comprehensive aggregated report for multi-peer targeted media command dispatch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MultiMediaCommandReport {
    pub ok: bool,
    pub selector: TargetSelector,
    pub command: String,
    pub target_count: usize,
    pub success_count: usize,
    pub skipped_offline_count: usize,
    pub failed_count: usize,
    pub dispatches: Vec<PeerMediaCommandSendItem>,
}

/// Status and configuration report for media control policy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaPolicyReport {
    pub ok: bool,
    pub policy: MediaControlPolicy,
    pub message: String,
}

/// Status report for current local or peer media playback state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaStatusReport {
    pub ok: bool,
    pub peer: Option<String>,
    pub state: Option<MediaStateFrame>,
}

/// Status report for current local or peer battery and power state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BatteryStatusReport {
    pub ok: bool,
    pub peer: Option<String>,
    pub state: Option<BatteryStateFrame>,
}

/// Status and configuration report for battery and power policy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BatteryPolicyReport {
    pub ok: bool,
    pub policy: BatteryPolicy,
    pub message: String,
}

/// Status report for local battery state broadcast to online mesh peers.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BatteryBroadcastReport {
    pub ok: bool,
    pub state: BatteryStateFrame,
    #[serde(alias = "sent_count")]
    pub broadcast_count: usize,
    pub message: String,
}

impl Node {
    /// Read the current inbound media control policy.
    pub fn media_policy(&self) -> MediaControlPolicy {
        self.shared
            .media_policy
            .lock()
            .expect("media_policy")
            .clone()
    }

    /// Comprehensive status and configuration report for media control policy.
    pub fn media_policy_report(&self) -> MediaPolicyReport {
        MediaPolicyReport {
            ok: true,
            policy: self.media_policy(),
            message: "media policy retrieved successfully".to_string(),
        }
    }

    /// Update the media control policy and persist to disk atomically with 0o600 permissions.
    pub fn set_media_policy(
        &self,
        policy: MediaControlPolicy,
    ) -> Result<MediaPolicyReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        save_media_policy(&self.shared.cfg.data_dir, &policy)
            .map_err(|e| CoreError::File(format!("failed to save media_policy.json: {e}")))?;
        *self.shared.media_policy.lock().expect("media_policy") = policy.clone();

        self.emit(UiEvent::media_policy_changed(
            policy.mode.as_str(),
            policy.allowed_groups.clone(),
            policy.allowed_tags.clone(),
            policy
                .allowed_types
                .iter()
                .map(|t| t.as_str().to_string())
                .collect(),
            policy.max_volume_limit,
            policy.allow_seek,
            now,
        ));

        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "media_policy_changed",
            None::<String>,
            format!(
                "Updated media control policy: mode={}, max_volume_limit={}, allow_seek={}, groups={:?}, tags={:?}, types={:?}",
                policy.mode.as_str(),
                policy.max_volume_limit,
                policy.allow_seek,
                policy.allowed_groups,
                policy.allowed_tags,
                policy.allowed_types,
            ),
            true,
        );

        Ok(MediaPolicyReport {
            ok: true,
            policy,
            message: "media control policy updated successfully".to_string(),
        })
    }

    /// Query current playback state for local device or a remote peer.
    pub fn media_get_state(
        &self,
        peer_target: Option<&str>,
    ) -> Result<MediaStatusReport, CoreError> {
        let resolved_peer = if let Some(target) = peer_target {
            let t = target.trim();
            if t.is_empty() || t == "local" || t == self.shared.identity.device_id().as_str() {
                None
            } else {
                Some(self.resolve_peer(t)?.to_string())
            }
        } else {
            None
        };

        let state = match resolved_peer.as_deref() {
            Some(peer_id) => {
                let states = self
                    .shared
                    .peer_media_states
                    .lock()
                    .expect("peer_media_states");
                states.get(peer_id).cloned()
            }
            None => {
                let st = self
                    .shared
                    .local_media_state
                    .lock()
                    .expect("local_media_state");
                Some(st.clone())
            }
        };

        Ok(MediaStatusReport {
            ok: true,
            peer: resolved_peer,
            state,
        })
    }

    /// Update local media playback state, sanitize metadata, enforce bounds, and broadcast to peers.
    pub fn media_update_local_state(
        &self,
        mut state: MediaStateFrame,
    ) -> Result<MediaStateFrame, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        state.title =
            MediaValidator::sanitize_text(&state.title, tetherly_core::MAX_MEDIA_TITLE_LEN);
        state.artist =
            MediaValidator::sanitize_text(&state.artist, tetherly_core::MAX_MEDIA_ARTIST_LEN);
        state.album =
            MediaValidator::sanitize_text(&state.album, tetherly_core::MAX_MEDIA_ALBUM_LEN);
        state.player_id =
            MediaValidator::sanitize_text(&state.player_id, tetherly_core::MAX_MEDIA_PLAYER_ID_LEN);
        if state.player_id.is_empty() {
            state.player_id = "default".to_string();
        }
        state.volume_percent = MediaValidator::clamp_volume(state.volume_percent);
        state.timestamp_ms = now_ms;

        {
            let mut local = self
                .shared
                .local_media_state
                .lock()
                .expect("local_media_state");
            *local = state.clone();
        }

        let local_id = self.shared.identity.device_id().to_string();
        let name = self.name();

        self.emit(UiEvent::media_state_changed(
            &local_id,
            &name,
            &state.player_id,
            state.state.as_str(),
            &state.title,
            &state.artist,
            state.volume_percent,
            state.muted,
            now_ms,
        ));

        // Broadcast to all live sessions so remote peers have immediate synchronized playback state
        let frame_opt = state.to_frame().ok();
        if let Some(frame) = frame_opt {
            let node = self.clone_handle();
            tokio::spawn(async move {
                let live = node.live_peers();
                for peer in live {
                    let _ = node.send_to(&peer.device_id, frame.clone()).await;
                }
            });
        }

        Ok(state)
    }

    /// Dispatch a media playback command to a specific peer over the Noise session.
    pub async fn media_send_command(
        &self,
        peer_target: &str,
        command: MediaCommand,
        target_player: Option<String>,
    ) -> Result<MediaCommandSendResult, CoreError> {
        let peer_id = self.resolve_peer(peer_target)?;
        let now_ms = self.shared.clock.unix_ms();
        let seq = self.shared.media_cmd_seq.fetch_add(1, Ordering::Relaxed);
        let cmd_id = format!("cmd_{}_{}", now_ms, seq);
        let cmd_label = command.as_label().to_string();

        let clean_player = target_player
            .map(|p| MediaValidator::sanitize_text(&p, tetherly_core::MAX_MEDIA_PLAYER_ID_LEN));

        let frame = MediaCommandFrame {
            id: cmd_id.clone(),
            command: command.clone(),
            target_player: clean_player.clone(),
            timestamp_ms: now_ms,
        };

        self.send_to(&peer_id, frame.to_frame()?).await?;

        let peer_str = peer_id.to_string();
        let alias = self.peer_alias(&peer_id);

        self.record_audit(
            AuditCategory::Peer,
            AuditSeverity::Info,
            "media_command_sent",
            Some(peer_str.clone()),
            format!(
                "Sent media command '{}' to peer '{}' (id: {})",
                cmd_label, peer_str, cmd_id
            ),
            true,
        );

        self.emit(UiEvent::media_command_dispatched(
            &cmd_id, &peer_str, &cmd_label, true, now_ms,
        ));

        Ok(MediaCommandSendResult {
            ok: true,
            id: cmd_id,
            peer: peer_str,
            peer_alias: alias,
            command: cmd_label,
            target_player: clean_player,
            timestamp_ms: now_ms,
        })
    }

    /// Fan out a media playback command to multiple peers matching a target selector.
    pub async fn media_send_command_multi(
        &self,
        selector: &TargetSelector,
        command: MediaCommand,
        target_player: Option<String>,
    ) -> Result<MultiMediaCommandReport, CoreError> {
        let targets = self.resolve_dispatch_targets(selector)?;
        let live = self.live_peers();
        let live_map: std::collections::HashSet<DeviceId> =
            live.into_iter().map(|p| p.device_id).collect();

        let now_ms = self.shared.clock.unix_ms();
        let cmd_label = command.as_label().to_string();
        let clean_player = target_player
            .map(|p| MediaValidator::sanitize_text(&p, tetherly_core::MAX_MEDIA_PLAYER_ID_LEN));

        let mut dispatches = Vec::with_capacity(targets.len());
        let mut success_count = 0;
        let mut skipped_offline_count = 0;
        let mut failed_count = 0;

        for peer_id in &targets {
            let peer_str = peer_id.to_string();
            let alias = self.peer_alias(peer_id);

            if !live_map.contains(peer_id) {
                skipped_offline_count += 1;
                dispatches.push(PeerMediaCommandSendItem {
                    peer: peer_str,
                    peer_alias: alias,
                    command_id: None,
                    success: false,
                    error: Some("peer is offline".to_string()),
                });
                continue;
            }

            let seq = self.shared.media_cmd_seq.fetch_add(1, Ordering::Relaxed);
            let cmd_id = format!("cmd_{}_{}", now_ms, seq);
            let frame = MediaCommandFrame {
                id: cmd_id.clone(),
                command: command.clone(),
                target_player: clean_player.clone(),
                timestamp_ms: now_ms,
            };

            match frame.to_frame() {
                Ok(inner_frame) => match self.send_to(peer_id, inner_frame).await {
                    Ok(_) => {
                        success_count += 1;
                        self.emit(UiEvent::media_command_dispatched(
                            &cmd_id, &peer_str, &cmd_label, true, now_ms,
                        ));
                        dispatches.push(PeerMediaCommandSendItem {
                            peer: peer_str,
                            peer_alias: alias,
                            command_id: Some(cmd_id),
                            success: true,
                            error: None,
                        });
                    }
                    Err(e) => {
                        failed_count += 1;
                        dispatches.push(PeerMediaCommandSendItem {
                            peer: peer_str,
                            peer_alias: alias,
                            command_id: Some(cmd_id),
                            success: false,
                            error: Some(e.to_string()),
                        });
                    }
                },
                Err(e) => {
                    failed_count += 1;
                    dispatches.push(PeerMediaCommandSendItem {
                        peer: peer_str,
                        peer_alias: alias,
                        command_id: Some(cmd_id),
                        success: false,
                        error: Some(e.to_string()),
                    });
                }
            }
        }

        self.record_audit(
            AuditCategory::Peer,
            AuditSeverity::Info,
            "media_multi_sent",
            None::<String>,
            format!(
                "Multicast media command '{}' via {} (targets: {}, success: {}, skipped: {}, failed: {})",
                cmd_label,
                selector.as_label(),
                targets.len(),
                success_count,
                skipped_offline_count,
                failed_count
            ),
            failed_count == 0,
        );

        self.emit(UiEvent::multi_dispatch_completed(
            "media",
            selector.as_label(),
            targets.len(),
            success_count,
            skipped_offline_count,
            failed_count,
            now_ms,
        ));

        Ok(MultiMediaCommandReport {
            ok: success_count > 0 || (targets.is_empty() && skipped_offline_count == 0),
            selector: selector.clone(),
            command: cmd_label,
            target_count: targets.len(),
            success_count,
            skipped_offline_count,
            failed_count,
            dispatches,
        })
    }

    /// Ingest and process an inbound media control command frame from a connected peer.
    pub fn receive_media_command(&self, peer: &DeviceId, mut frame: MediaCommandFrame) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_alias(peer).unwrap_or_else(|| peer_str.clone());
        let policy = self.media_policy();

        // 0. §190 rate limit: every accepted frame runs the local playback
        //    state machine, two UiEvents and an audit entry, so the ingest
        //    path must not be unthrottled (clip/notify/handoff are limited
        //    the same way).
        if !self
            .shared
            .media_limiter
            .lock()
            .expect("media_limiter")
            .allow(peer, now_ms)
        {
            debug!(peer = %peer, "inbound media command rate-limited");
            return;
        }

        // 1. Ingress mode gate
        if !policy.mode.is_enabled() {
            debug!(peer = %peer, "inbound media command ignored: policy is disabled");
            self.record_audit(
                AuditCategory::Peer,
                AuditSeverity::Notice,
                "media_command_blocked",
                Some(peer_str.clone()),
                format!("Blocked media command from {peer} due to disabled policy"),
                false,
            );
            return;
        }

        // 2. Profile eligibility check
        let profile = self.peer_profile(peer);
        if !policy.is_peer_eligible(&profile) {
            debug!(peer = %peer, "inbound media command blocked: sender profile not eligible");
            self.record_audit(
                AuditCategory::Peer,
                AuditSeverity::Warning,
                "media_command_blocked",
                Some(peer_str.clone()),
                format!(
                    "Blocked media command from {peer}: sender profile not eligible under policy"
                ),
                false,
            );
            return;
        }

        // 3. Command specific guards (seek disallowed, volume clamping)
        match &mut frame.command {
            MediaCommand::Seek { .. } => {
                if !policy.allow_seek {
                    debug!(peer = %peer, "inbound media seek command blocked: seek is disabled by policy");
                    self.record_audit(
                        AuditCategory::Peer,
                        AuditSeverity::Notice,
                        "media_command_blocked",
                        Some(peer_str.clone()),
                        format!("Blocked media seek command from {peer}: seek disabled by policy"),
                        false,
                    );
                    return;
                }
            }
            MediaCommand::SetVolume {
                ref mut volume_percent,
            } => {
                let clamped = policy.clamp_volume(*volume_percent);
                *volume_percent = clamped;
            }
            _ => {}
        }

        let cmd_label = frame.command.as_label().to_string();

        // 4. Update local player state machine
        let mut updated_state = {
            let mut state = self
                .shared
                .local_media_state
                .lock()
                .expect("local_media_state");
            match &frame.command {
                MediaCommand::Play => {
                    state.state = PlaybackState::Playing;
                    state.can_play = false;
                    state.can_pause = true;
                }
                MediaCommand::Pause => {
                    state.state = PlaybackState::Paused;
                    state.can_play = true;
                    state.can_pause = false;
                }
                MediaCommand::PlayPause => {
                    if state.state == PlaybackState::Playing {
                        state.state = PlaybackState::Paused;
                        state.can_play = true;
                        state.can_pause = false;
                    } else {
                        state.state = PlaybackState::Playing;
                        state.can_play = false;
                        state.can_pause = true;
                    }
                }
                MediaCommand::Stop => {
                    state.state = PlaybackState::Stopped;
                    state.position_ms = 0;
                    state.can_play = true;
                    state.can_pause = false;
                }
                MediaCommand::Next => {
                    state.position_ms = 0;
                }
                MediaCommand::Previous => {
                    state.position_ms = 0;
                }
                MediaCommand::Seek { offset_ms } => {
                    let new_pos = (state.position_ms as i64 + offset_ms).max(0) as u64;
                    state.position_ms = if state.duration_ms > 0 {
                        new_pos.min(state.duration_ms)
                    } else {
                        new_pos
                    };
                }
                MediaCommand::SetVolume { volume_percent } => {
                    state.volume_percent = *volume_percent;
                    if *volume_percent > 0 && state.muted {
                        state.muted = false;
                    }
                }
                MediaCommand::ToggleMute => {
                    state.muted = !state.muted;
                }
            }
            state.timestamp_ms = now_ms;
            state.clone()
        };

        let executor = self.media_executor();
        let command_for_exec = frame.command.clone();
        if !executor.may_block() {
            match executor.execute(&command_for_exec, &updated_state) {
                Ok(Some(rb)) => {
                    updated_state = self.apply_media_volume_readback(
                        &command_for_exec,
                        rb,
                        policy.max_volume_limit,
                        now_ms,
                    );
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(%err, cmd = %cmd_label, "desktop media executor failed");
                }
            }
            self.emit_media_command_applied(
                &peer_str,
                &alias,
                &frame.id,
                &cmd_label,
                frame.target_player.as_deref(),
                &updated_state,
                now_ms,
            );
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                if let Ok(state_frame) = updated_state.to_frame() {
                    let node = self.clone_handle();
                    let peer_cloned = peer.clone();
                    rt.spawn(async move {
                        let _ = node.send_to(&peer_cloned, state_frame).await;
                    });
                }
            }
            return;
        }

        self.emit_media_command_applied(
            &peer_str,
            &alias,
            &frame.id,
            &cmd_label,
            frame.target_player.as_deref(),
            &updated_state,
            now_ms,
        );
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let node = self.clone_handle();
            let peer_cloned = peer.clone();
            let state_snapshot = updated_state.clone();
            let max_vol = policy.max_volume_limit;
            rt.spawn(async move {
                let cmd_clone = command_for_exec.clone();
                let snap_clone = state_snapshot.clone();
                let exec_res =
                    tokio::task::spawn_blocking(move || executor.execute(&cmd_clone, &snap_clone))
                        .await;
                let final_state = match exec_res {
                    Ok(Ok(Some(rb))) => {
                        let ts = node.shared.clock.unix_ms();
                        let updated =
                            node.apply_media_volume_readback(&command_for_exec, rb, max_vol, ts);
                        if updated.volume_percent != state_snapshot.volume_percent
                            || updated.muted != state_snapshot.muted
                        {
                            let local_id = node.shared.identity.device_id().to_string();
                            let local_name = node.name();
                            node.emit(UiEvent::media_state_changed(
                                &local_id,
                                &local_name,
                                &updated.player_id,
                                updated.state.as_str(),
                                &updated.title,
                                &updated.artist,
                                updated.volume_percent,
                                updated.muted,
                                ts,
                            ));
                        }
                        updated
                    }
                    Ok(Ok(None)) => state_snapshot,
                    Ok(Err(err)) => {
                        tracing::warn!(%err, "desktop media executor failed");
                        state_snapshot
                    }
                    Err(join_err) => {
                        tracing::warn!(%join_err, "desktop media executor task failed");
                        state_snapshot
                    }
                };
                if let Ok(state_frame) = final_state.to_frame() {
                    let _ = node.send_to(&peer_cloned, state_frame).await;
                }
            });
        } else if let Ok(Some(rb)) = executor.execute(&command_for_exec, &updated_state) {
            self.apply_media_volume_readback(
                &command_for_exec,
                rb,
                policy.max_volume_limit,
                now_ms,
            );
        }
    }

    /// Install a custom [`MediaExecutor`] (used by unit tests to intercept OS media calls).
    pub fn set_media_executor(&self, executor: Arc<dyn MediaExecutor>) {
        *self.shared.media_executor.lock().expect("media_executor") = executor;
    }

    /// Return the currently configured [`MediaExecutor`].
    pub fn media_executor(&self) -> Arc<dyn MediaExecutor> {
        self.shared
            .media_executor
            .lock()
            .expect("media_executor")
            .clone()
    }

    fn apply_media_volume_readback(
        &self,
        command: &MediaCommand,
        rb: MediaVolumeReadback,
        max_volume_limit: u8,
        now_ms: u64,
    ) -> MediaStateFrame {
        let clamped_vol = match command {
            MediaCommand::SetVolume { .. } => rb.volume_percent.min(max_volume_limit),
            _ => rb.volume_percent.min(100),
        };
        let mut state = self
            .shared
            .local_media_state
            .lock()
            .expect("local_media_state");
        state.volume_percent = clamped_vol;
        state.muted = rb.muted;
        state.timestamp_ms = now_ms;
        state.clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_media_command_applied(
        &self,
        peer_str: &str,
        alias: &str,
        frame_id: &str,
        cmd_label: &str,
        target_player: Option<&str>,
        updated_state: &MediaStateFrame,
        now_ms: u64,
    ) {
        // 5. Zero-Plaintext observability events
        self.emit(UiEvent::media_command_received(
            frame_id,
            peer_str,
            alias,
            cmd_label,
            target_player,
            now_ms,
        ));

        let local_id = self.shared.identity.device_id().to_string();
        let local_name = self.name();

        self.emit(UiEvent::media_state_changed(
            &local_id,
            &local_name,
            &updated_state.player_id,
            updated_state.state.as_str(),
            &updated_state.title,
            &updated_state.artist,
            updated_state.volume_percent,
            updated_state.muted,
            now_ms,
        ));

        self.record_audit(
            AuditCategory::Peer,
            AuditSeverity::Info,
            "media_command_executed",
            Some(peer_str.to_string()),
            format!(
                "Executed media command '{}' from {} (state: {})",
                cmd_label,
                alias,
                updated_state.state.as_str()
            ),
            true,
        );
    }

    /// Ingest and cache an inbound media playback state frame from a connected peer.
    pub fn receive_media_state(&self, peer: &DeviceId, mut frame: MediaStateFrame) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_alias(peer).unwrap_or_else(|| peer_str.clone());

        // §190 rate limit: same ingest-path parity as receive_media_command —
        // every accepted frame ends in a peer_media_states rewrite + UiEvent.
        if !self
            .shared
            .media_limiter
            .lock()
            .expect("media_limiter")
            .allow(peer, now_ms)
        {
            debug!(peer = %peer, "inbound media state rate-limited");
            return;
        }

        frame.title =
            MediaValidator::sanitize_text(&frame.title, tetherly_core::MAX_MEDIA_TITLE_LEN);
        frame.artist =
            MediaValidator::sanitize_text(&frame.artist, tetherly_core::MAX_MEDIA_ARTIST_LEN);
        frame.album =
            MediaValidator::sanitize_text(&frame.album, tetherly_core::MAX_MEDIA_ALBUM_LEN);
        frame.player_id =
            MediaValidator::sanitize_text(&frame.player_id, tetherly_core::MAX_MEDIA_PLAYER_ID_LEN);
        if frame.player_id.is_empty() {
            frame.player_id = "default".to_string();
        }
        frame.volume_percent = MediaValidator::clamp_volume(frame.volume_percent);
        frame.timestamp_ms = now_ms;

        {
            let mut states = self
                .shared
                .peer_media_states
                .lock()
                .expect("peer_media_states");
            states.insert(peer_str.clone(), frame.clone());
        }

        self.emit(UiEvent::media_state_changed(
            &peer_str,
            &alias,
            &frame.player_id,
            frame.state.as_str(),
            &frame.title,
            &frame.artist,
            frame.volume_percent,
            frame.muted,
            now_ms,
        ));
    }

    /// Read the currently active battery and power management policy.
    pub fn battery_policy(&self) -> BatteryPolicy {
        self.shared
            .battery_policy
            .lock()
            .expect("battery_policy")
            .clone()
    }

    /// Status and configuration report for battery policy.
    pub fn battery_policy_report(&self) -> BatteryPolicyReport {
        BatteryPolicyReport {
            ok: true,
            policy: self.battery_policy(),
            message: "current battery policy".to_string(),
        }
    }

    /// Update and persist battery management policy with POSIX 0o600 permissions and atomic consistency.
    pub fn set_battery_policy(
        &self,
        mut policy: BatteryPolicy,
    ) -> Result<BatteryPolicyReport, CoreError> {
        policy.sanitize();
        save_battery_policy(&self.shared.cfg.data_dir, &policy)
            .map_err(|e| CoreError::File(format!("failed to save battery_policy.json: {e}")))?;
        {
            let mut p = self.shared.battery_policy.lock().expect("battery_policy");
            *p = policy.clone();
        }

        let now = self.shared.clock.unix_ms();
        self.emit(UiEvent::battery_policy_changed(
            policy.low_battery_threshold,
            policy.critical_battery_threshold,
            policy.alert_on_low_battery,
            policy.auto_throttle_on_battery_saver,
            policy.allowed_groups.clone(),
            policy.allowed_tags.clone(),
            policy
                .allowed_types
                .iter()
                .map(|t| t.as_str().to_string())
                .collect(),
            now,
        ));

        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "battery_policy_changed",
            None::<String>,
            format!(
                "Updated battery policy: low_threshold={}, critical_threshold={}, alert={}, throttle={}, groups={:?}, tags={:?}, types={:?}",
                policy.low_battery_threshold,
                policy.critical_battery_threshold,
                policy.alert_on_low_battery,
                policy.auto_throttle_on_battery_saver,
                policy.allowed_groups,
                policy.allowed_tags,
                policy.allowed_types,
            ),
            true,
        );

        Ok(BatteryPolicyReport {
            ok: true,
            policy,
            message: "battery policy updated successfully".to_string(),
        })
    }

    /// Query current battery and power state for local device or a remote peer.
    pub fn battery_get_state(
        &self,
        peer_target: Option<&str>,
    ) -> Result<BatteryStatusReport, CoreError> {
        let resolved_peer = if let Some(target) = peer_target {
            let t = target.trim();
            if t.is_empty() || t == "local" || t == self.shared.identity.device_id().as_str() {
                None
            } else {
                Some(self.resolve_peer(t)?.to_string())
            }
        } else {
            None
        };

        let state = match resolved_peer.as_deref() {
            Some(peer_id) => {
                let states = self
                    .shared
                    .peer_battery_states
                    .lock()
                    .expect("peer_battery_states");
                states.get(peer_id).cloned()
            }
            None => {
                let st = self
                    .shared
                    .local_battery_state
                    .lock()
                    .expect("local_battery_state");
                Some(st.clone())
            }
        };

        Ok(BatteryStatusReport {
            ok: true,
            peer: resolved_peer,
            state,
        })
    }

    /// Update local battery state, clamp bounds, and broadcast TYPE_BATTERY_STATE to all online mesh peers.
    pub async fn battery_update_local_state(
        &self,
        mut state: BatteryStateFrame,
    ) -> Result<BatteryBroadcastReport, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        state.battery_level = BatteryValidator::clamp_level(state.battery_level);
        state.health_percent = BatteryValidator::clamp_health(state.health_percent);
        state.timestamp_ms = now_ms;

        {
            let mut local = self
                .shared
                .local_battery_state
                .lock()
                .expect("local_battery_state");
            *local = state.clone();
        }

        let local_id = self.shared.identity.device_id().to_string();
        let name = self.name();

        self.emit(UiEvent::battery_state_changed(
            &local_id,
            &name,
            state.battery_level,
            state.is_charging,
            state.power_source.as_str(),
            state.battery_saver,
            state.health_percent,
            now_ms,
        ));

        let frame = state.to_inner_frame()?;
        let live = self.live_peers();
        let mut sent_count = 0;
        for peer in live {
            if self.send_to(&peer.device_id, frame.clone()).await.is_ok() {
                sent_count += 1;
            }
        }

        Ok(BatteryBroadcastReport {
            ok: true,
            state,
            broadcast_count: sent_count,
            message: format!("battery state updated and broadcasted to {sent_count} peers"),
        })
    }

    /// Ingest and cache an inbound battery state frame from a connected peer, triggering low/critical battery alerts.
    pub fn receive_battery_state(&self, peer: &DeviceId, mut frame: BatteryStateFrame) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_alias(peer).unwrap_or_else(|| peer_str.clone());

        frame.battery_level = BatteryValidator::clamp_level(frame.battery_level);
        frame.health_percent = BatteryValidator::clamp_health(frame.health_percent);
        frame.timestamp_ms = now_ms;

        let policy = self.battery_policy();
        let profile = self.peer_profile(peer);

        if !policy.is_peer_eligible(&profile) {
            debug!(peer = %peer, "inbound battery update ignored: sender profile not eligible under battery policy");
            return;
        }

        {
            let mut states = self
                .shared
                .peer_battery_states
                .lock()
                .expect("peer_battery_states");
            states.insert(peer_str.clone(), frame.clone());
        }

        self.emit(UiEvent::battery_state_changed(
            &peer_str,
            &alias,
            frame.battery_level,
            frame.is_charging,
            frame.power_source.as_str(),
            frame.battery_saver,
            frame.health_percent,
            now_ms,
        ));

        // Low / Critical battery alert checking when discharging
        if policy.alert_on_low_battery && !frame.is_charging {
            if frame.battery_level <= policy.critical_battery_threshold {
                self.emit(UiEvent::battery_low_alert(
                    &peer_str,
                    &alias,
                    frame.battery_level,
                    true,
                    now_ms,
                ));
                self.record_audit(
                    AuditCategory::Peer,
                    AuditSeverity::Alert,
                    "battery_critical_alert",
                    Some(peer_str.clone()),
                    format!(
                        "CRITICAL battery alert for {}: level at {}% (threshold: {}%)",
                        alias, frame.battery_level, policy.critical_battery_threshold
                    ),
                    true,
                );
            } else if frame.battery_level <= policy.low_battery_threshold {
                self.emit(UiEvent::battery_low_alert(
                    &peer_str,
                    &alias,
                    frame.battery_level,
                    false,
                    now_ms,
                ));
                self.record_audit(
                    AuditCategory::Peer,
                    AuditSeverity::Warning,
                    "battery_low_alert",
                    Some(peer_str.clone()),
                    format!(
                        "Low battery alert for {}: level at {}% (threshold: {}%)",
                        alias, frame.battery_level, policy.low_battery_threshold
                    ),
                    true,
                );
            }
        }
    }
}

#[cfg(test)]
mod media_executor_tests {
    use super::*;
    use std::sync::Mutex;

    struct MockMediaExecutor {
        calls: Mutex<Vec<MediaCommand>>,
        readback: Mutex<Option<MediaVolumeReadback>>,
    }

    impl MockMediaExecutor {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                readback: Mutex::new(None),
            }
        }
    }

    impl MediaExecutor for MockMediaExecutor {
        fn execute(
            &self,
            command: &MediaCommand,
            _snapshot: &MediaStateFrame,
        ) -> Result<Option<MediaVolumeReadback>, String> {
            self.calls.lock().unwrap().push(command.clone());
            Ok(*self.readback.lock().unwrap())
        }
    }

    #[tokio::test]
    async fn receive_media_command_executes_after_clamp_and_echoes_media_state() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("media-exec-echo");
        let peer = DeviceId::from_id_pk(&[44u8; 32]);
        let (peer_tx, mut peer_rx) = tokio::sync::mpsc::channel(8);
        {
            let mut sessions = node.shared.sessions.lock().await;
            sessions.insert(peer.clone(), peer_tx);
        }

        let mut pol = node.media_policy();
        pol.mode = tetherly_core::MediaControlMode::Allow;
        pol.max_volume_limit = 80;
        node.set_media_policy(pol).unwrap();

        let mock = Arc::new(MockMediaExecutor::new());
        *mock.readback.lock().unwrap() = Some(MediaVolumeReadback {
            volume_percent: 62,
            muted: false,
        });
        node.set_media_executor(mock.clone());

        node.receive_media_command(
            &peer,
            MediaCommandFrame {
                id: "mc_vol".into(),
                command: MediaCommand::SetVolume { volume_percent: 95 },
                target_player: None,
                timestamp_ms: 1_000,
            },
        );

        let recorded = mock.calls.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![MediaCommand::SetVolume { volume_percent: 80 }]
        );

        let cur = node.media_get_state(None).unwrap().state.unwrap();
        assert_eq!(cur.volume_percent, 62);
        assert!(!cur.muted);

        let echoed = tokio::time::timeout(std::time::Duration::from_secs(2), peer_rx.recv())
            .await
            .expect("media state echo timeout")
            .expect("media state echo frame");
        assert_eq!(echoed.ty, tetherly_core::TYPE_MEDIA_STATE);
        let echoed_state = MediaStateFrame::from_payload(&echoed.payload).unwrap();
        assert_eq!(echoed_state.volume_percent, 62);
        assert!(!echoed_state.muted);

        // ToggleMute updates via readback and echoes updated mute state.
        *mock.readback.lock().unwrap() = Some(MediaVolumeReadback {
            volume_percent: 62,
            muted: true,
        });
        node.receive_media_command(
            &peer,
            MediaCommandFrame {
                id: "mc_mute".into(),
                command: MediaCommand::ToggleMute,
                target_player: None,
                timestamp_ms: 1_010,
            },
        );
        let cur = node.media_get_state(None).unwrap().state.unwrap();
        assert!(cur.muted);
        let echoed2 = tokio::time::timeout(std::time::Duration::from_secs(2), peer_rx.recv())
            .await
            .expect("second media state echo timeout")
            .expect("second media state echo frame");
        assert_eq!(echoed2.ty, tetherly_core::TYPE_MEDIA_STATE);
        let echoed_state2 = MediaStateFrame::from_payload(&echoed2.payload).unwrap();
        assert!(echoed_state2.muted);

        // Seek on PlatformMediaExecutor never calls OS audio hardware and returns Ok(None) on Win/mac.
        let snap = cur.clone();
        let expected = if cfg!(any(windows, target_os = "macos")) {
            None
        } else {
            Some(MediaVolumeReadback {
                volume_percent: snap.volume_percent,
                muted: snap.muted,
            })
        };
        assert_eq!(
            PlatformMediaExecutor
                .execute(&MediaCommand::Seek { offset_ms: 1000 }, &snap)
                .unwrap(),
            expected
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
