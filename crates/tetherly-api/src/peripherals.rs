// SPDX-License-Identifier: Apache-2.0 OR MIT
use serde::{Deserialize, Serialize};

// ---- §165b: camera domain ----

/// One active camera streaming session (legacy `ActiveCameraSession`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveCameraSessionDto {
    pub session_id: String,
    pub peer_id: String,
    /// `CameraRole` snake_case string (`viewer`/`lens`).
    pub role: String,
    pub lens_id: String,
    pub width: u32,
    pub height: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub target_fps: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub current_fps: u32,
    /// `CameraCodec` snake_case string.
    pub codec: String,
    pub flashlight_on: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub zoom_ratio: f32,
    #[cfg_attr(test, ts(type = "number"))]
    pub frames_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub frames_received: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_transferred: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_activity_ms: u64,
}

/// `GET /camera` report (legacy `CameraStatusReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CameraStatus {
    pub active: bool,
    #[cfg_attr(test, ts(optional))]
    pub session: Option<ActiveCameraSessionDto>,
    pub policy: CameraPolicyDto,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /camera/attach` + `POST /camera/detach` decision report
/// (legacy `CameraDecisionReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CameraDecision {
    pub action: String,
    #[cfg_attr(test, ts(optional))]
    pub session_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer_id: Option<String>,
    /// `CameraRole` snake_case string.
    #[cfg_attr(test, ts(optional))]
    pub role: Option<String>,
    pub message: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// The camera policy as one flat resource (legacy `CameraPolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CameraPolicyDto {
    pub enabled: bool,
    pub allow_inbound_stream: bool,
    pub allow_remote_capture: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_resolution_width: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_resolution_height: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_fps: u32,
    pub enforce_privacy_shutter_indicator: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub idle_timeout_secs: u32,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
}

/// `PATCH /camera/policy` body: sparse policy fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct CameraPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_inbound_stream: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_remote_capture: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_resolution_width: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_resolution_height: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_fps: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub enforce_privacy_shutter_indicator: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub idle_timeout_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// `POST /camera/attach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct CameraAttachRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub lens_id: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub width: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub height: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub fps: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub codec: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub flashlight: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub zoom: Option<f32>,
}

/// `POST /camera/detach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct CameraDetachRequest {
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

// ---- §165b: mic domain ----

/// One active microphone session (legacy `ActiveMicrophoneSession`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveMicSessionDto {
    pub session_id: String,
    pub peer_id: String,
    /// `MicRole` snake_case string (`listener`/`source`).
    pub role: String,
    /// `MicMode` snake_case string (`stream`/`intercom`).
    pub mode: String,
    pub mic_id: String,
    /// `MicCodec` snake_case string.
    pub codec: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub sample_rate: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub channels: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub gain: f32,
    pub muted: bool,
    pub noise_suppression: bool,
    pub echo_cancellation: bool,
    pub auto_gain: bool,
    pub privacy_indicator_active: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub frames_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub frames_received: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_transferred: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_activity_ms: u64,
}

/// `GET /mic` report (legacy `MicrophoneStatusReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MicStatus {
    pub active: bool,
    #[cfg_attr(test, ts(optional))]
    pub session: Option<ActiveMicSessionDto>,
    pub policy: MicPolicyDto,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /mic/attach` + `POST /mic/detach` decision report
/// (legacy `MicrophoneDecisionReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MicDecision {
    pub action: String,
    #[cfg_attr(test, ts(optional))]
    pub session_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer_id: Option<String>,
    /// `MicRole` snake_case string.
    #[cfg_attr(test, ts(optional))]
    pub role: Option<String>,
    pub message: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// The microphone policy as one flat resource (legacy `MicrophonePolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MicPolicyDto {
    pub enabled: bool,
    pub allow_inbound_stream: bool,
    pub allow_remote_capture: bool,
    pub allow_intercom: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_sample_rate: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_session_duration_secs: u32,
    pub enforce_privacy_indicator: bool,
    pub default_muted: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub idle_timeout_secs: u32,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
}

/// `PATCH /mic/policy` body: sparse policy fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MicPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_inbound_stream: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_remote_capture: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_intercom: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_sample_rate: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_session_duration_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub enforce_privacy_indicator: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub default_muted: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub idle_timeout_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// `POST /mic/attach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MicAttachRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub mic_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub mode: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub codec: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub sample_rate: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub channels: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub gain: Option<f32>,
    #[cfg_attr(test, ts(optional))]
    pub muted: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub noise_suppression: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub echo_cancellation: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub auto_gain: Option<bool>,
}

/// `POST /mic/detach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MicDetachRequest {
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

// ---- §165b: audio routing domain ----

/// Spatial position (x/y/z metres).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SpatialPositionDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub x: f32,
    #[cfg_attr(test, ts(type = "number"))]
    pub y: f32,
    #[cfg_attr(test, ts(type = "number"))]
    pub z: f32,
}

/// One active audio-routing session (legacy `ActiveAudioRoutingSession`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveAudioSessionDto {
    pub session_id: String,
    pub peer_id: String,
    /// `AudioRoutingRole` snake_case string (`speaker`/`source`).
    pub role: String,
    /// `AudioChannelLayout` snake_case string (`mono`/`stereo`).
    pub layout: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub sample_rate: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub channels: u8,
    /// `AudioSampleFormat` snake_case string.
    pub format: String,
    /// `AudioStreamCodec` snake_case string.
    pub codec: String,
    #[cfg_attr(test, ts(optional))]
    pub spatial_pos: Option<SpatialPositionDto>,
    #[cfg_attr(test, ts(type = "number"))]
    pub volume_gain: f32,
    #[cfg_attr(test, ts(type = "number"))]
    pub chunks_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub chunks_received: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_transferred: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_activity_ms: u64,
}

/// `GET /audio` report (legacy `AudioRoutingStatusReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AudioStatus {
    pub active: bool,
    #[cfg_attr(test, ts(optional))]
    pub session: Option<ActiveAudioSessionDto>,
    pub policy: AudioPolicyDto,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /audio/attach` + `POST /audio/detach` decision report
/// (legacy `AudioRoutingDecisionReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AudioDecision {
    pub action: String,
    #[cfg_attr(test, ts(optional))]
    pub session_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer_id: Option<String>,
    /// `AudioRoutingRole` snake_case string.
    #[cfg_attr(test, ts(optional))]
    pub role: Option<String>,
    pub message: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// The audio-routing policy as one flat resource (legacy `AudioRoutingPolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AudioPolicyDto {
    pub enabled: bool,
    pub allow_inbound_sink: bool,
    pub allow_outbound_routing: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_volume_limit: u8,
    pub allow_spatial_rendering: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub idle_timeout_secs: u32,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
}

/// `PATCH /audio/policy` body: sparse policy fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct AudioPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_inbound_sink: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_outbound_routing: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_volume_limit: Option<u8>,
    #[cfg_attr(test, ts(optional))]
    pub allow_spatial_rendering: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub idle_timeout_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// `POST /audio/attach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct AudioAttachRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub layout: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub sample_rate: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub channels: Option<u8>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub spatial_x: Option<f32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub spatial_y: Option<f32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub spatial_z: Option<f32>,
    #[cfg_attr(test, ts(optional))]
    pub spatial_position: Option<SpatialPositionDto>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub volume_gain: Option<f32>,
}

/// `POST /audio/detach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct AudioDetachRequest {
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

// ---- §165b: virtual display domain ----

/// Display geometry and refresh rate (legacy core `VirtualDisplayMode`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DisplayModeDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub width: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub height: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub refresh_rate: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub scale_factor: f32,
    /// `VirtualDisplayPixelFormat` lowercase string (`bgra8`/`rgba8`).
    pub pixel_format: String,
}

/// One active virtual-display session (legacy `ActiveVirtualDisplaySession`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveDisplaySessionDto {
    pub session_id: String,
    pub peer_id: String,
    /// `VirtualDisplayRole` snake_case string (`viewer`/`host`).
    pub role: String,
    /// `DisplayEdge` snake_case string.
    pub assigned_edge: String,
    /// Display geometry as advertised by the host peer.
    pub mode: DisplayModeDto,
    /// `VirtualDisplayCodec` snake_case string.
    pub codec: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub target_fps: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub current_fps: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub rtt_us: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub dropped_frames: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_activity_ms: u64,
}

/// `GET /display/virtual` report (legacy `VirtualDisplayStatusReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DisplayVirtualStatus {
    pub active: bool,
    #[cfg_attr(test, ts(optional))]
    pub session: Option<ActiveDisplaySessionDto>,
    pub policy: DisplayPolicyDto,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /display/virtual/attach` + `.../detach` decision report
/// (legacy `VirtualDisplayDecisionReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DisplayDecision {
    pub action: String,
    #[cfg_attr(test, ts(optional))]
    pub session_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer_id: Option<String>,
    /// `VirtualDisplayRole` snake_case string.
    #[cfg_attr(test, ts(optional))]
    pub role: Option<String>,
    pub message: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// The virtual-display policy as one flat resource (legacy `VirtualDisplayPolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DisplayPolicyDto {
    pub enabled: bool,
    pub allow_hosting: bool,
    pub allow_remote_extend: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_resolution_width: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_resolution_height: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_fps: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub idle_timeout_secs: u32,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
}

/// `PATCH /display/virtual/policy` body: sparse policy fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct DisplayPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_hosting: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_remote_extend: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_resolution_width: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_resolution_height: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_fps: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub idle_timeout_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// `POST /display/virtual/attach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct DisplayAttachRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub edge: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub width: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub height: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub fps: Option<u32>,
}

/// `POST /display/virtual/detach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct DisplayDetachRequest {
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

// ---- §165a: ANCS domain ----

/// One ANCS open-rule allowlist entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AncsRule {
    pub app_id: String,
    pub url: String,
}

/// `GET /ancs` report (legacy `AncsReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AncsStatus {
    pub attached: bool,
    pub state: String,
    #[cfg_attr(test, ts(optional))]
    pub peripheral: Option<String>,
    /// Next reconnect attempt (absent when not scheduled).
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub retry_at_ms: Option<u64>,
    pub rules: Vec<AncsRule>,
    pub allowlist: Vec<String>,
}

/// `POST /ancs/connect` report (legacy `AncsConnectReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AncsConnectReport {
    pub state: String,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub retry_at_ms: Option<u64>,
    pub message: String,
}

/// `POST /ancs/disconnect` report (legacy `AncsDisconnectReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AncsDisconnectReport {
    pub state: String,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub retry_at_ms: Option<u64>,
    pub message: String,
}

/// `POST /ancs/allow` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct AncsAllowRequest {
    pub app_id: String,
    #[serde(default = "default_ancs_url")]
    pub url: String,
}

fn default_ancs_url() -> String {
    String::new()
}

/// `POST /ancs/allow` + `DELETE /ancs/allow` report
/// (legacy `AncsRuleReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AncsRuleReport {
    /// `"add"` or `"remove"`.
    pub action: String,
    #[cfg_attr(test, ts(optional))]
    pub rule: Option<AncsRule>,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_rules: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /ancs/rules/clear` report (legacy `AncsClearRulesReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AncsClearRulesReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub cleared_count: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_rules: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `DELETE /ancs/allow` body variant (query `app_id` preferred).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct AncsRemoveRequest {
    #[cfg_attr(test, ts(optional))]
    pub app_id: Option<String>,
}
