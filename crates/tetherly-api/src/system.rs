// SPDX-License-Identifier: Apache-2.0 OR MIT
use crate::*;
use serde::{Deserialize, Serialize};

/// Listening ports of the local node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Ports {
    pub control: u16,
    pub file: u16,
    pub input: u16,
    pub screen: u16,
    pub ui: u16,
}

/// Peer counts shown in the overview header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerCounts {
    #[cfg_attr(test, ts(type = "number"))]
    pub live: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub trusted: u64,
}

/// `GET /api/v1/system` — identity, version and capabilities of this node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct System {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub version: String,
    pub api: u32,
    pub pid: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub uptime_secs: u64,
    pub ports: Ports,
    pub peers: PeerCounts,
    /// Wire capabilities this node advertises to peers.
    pub caps: Vec<String>,
    /// Locally enabled feature flags.
    pub features: Vec<String>,
    /// §145: no overlay sidecar is up — LAN-only operation. Drives the CLI
    /// status line and the SPA badge.
    pub lan_only: bool,
}

/// Pairing state. The PIN itself is never pushed on the event stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Pairing {
    pub pin_active: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub pin_expires_in_secs: u64,
}

/// Who holds the cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Input {
    /// Node-centric seat word: on the controller `remote` means "my cursor is
    /// on the peer"; on the target `remote` means "the controller's cursor
    /// entered this screen". Clients label by `cursor_here`, not this.
    pub seat: String,
    pub channel_open: bool,
    pub peer: Option<String>,
    /// This node's role in the active input tunnel (§229): `controller`,
    /// `target`, `session_controller`, `session_target`; `None` without a
    /// tunnel.
    pub role: Option<String>,
    /// Role-neutral "the keyboard/mouse are on this machine" bit (§229):
    /// the daemon folds `role` + `seat` so every node labels the same
    /// physical fact the same way.
    pub cursor_here: bool,
    /// True while input is locked to the local screen (manual toggle or
    /// foreground fullscreen auto-lock).
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub locked: bool,
    /// Active lock policy mode: `outbound_only` | `both`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub lock_mode: Option<String>,
    /// Cause of the active lock when `locked == true`: `manual` | `fullscreen`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub lock_reason: Option<String>,
    /// Unix ms timestamp when a timed manual lock automatically expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub lock_expires_at_ms: Option<u64>,
    /// True while host input injection health is degraded.
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub inject_degraded: bool,
}

/// Full client-visible state; the first frame of every event stream.
/// Sections are added as resources land; clients ignore unknown fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Snapshot {
    pub system: System,
    pub devices: Vec<Device>,
    pub pairing: Pairing,
    pub input: Input,
}

/// Hits on one frozen `/api/*` route, by caller class (ADR-139 §9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LegacyRouteHits {
    pub method: String,
    pub route: String,
    /// `cli` | `browser` | `android` | `curl` | `other`.
    pub caller: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
}

/// `GET /diagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Diagnostics {
    /// Current event-stream sequence number.
    #[cfg_attr(test, ts(type = "number"))]
    pub event_seq: u64,
    pub legacy_routes: Vec<LegacyRouteHits>,
}

/// `GET /diagnostics/logs?tail=&level=&grep=`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LogTail {
    pub lines: Vec<String>,
}

/// Active log filter (`PATCH /diagnostics/log-level` response).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LogLevel {
    pub filter: String,
    pub baseline: String,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub revert_at_ms: Option<u64>,
}

/// `PATCH /diagnostics/log-level`: set `filter` (optionally auto-reverting)
/// or `reset` to the baseline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct LogLevelRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub filter: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub reset: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub revert_after_secs: Option<u64>,
}

/// §145: session aggregate transfer metrics across inbound and outbound
/// files (legacy `/api/state` `transfer_stats` shape, field-for-field).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TransferStats {
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_received: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub completed_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub failed_count: u64,
}

/// §145: `GET /diagnostics/sys` — process and host telemetry (§4.2 puts
/// 内存/流量 under diagnostics). Field names mirror the legacy `/api/sys`
/// report so the CLI's human printer needs no reshaping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SysTelemetry {
    pub ok: bool,
    pub node_name: String,
    pub device_id: String,
    pub process: SysProcess,
    pub host: SysHost,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// §145: one process sample (legacy `/api/sys` `process` object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SysProcess {
    #[cfg_attr(test, ts(type = "number"))]
    pub pid: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub uptime_secs: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rss_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub virt_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub thread_count: u32,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub open_fds: Option<u32>,
    #[cfg_attr(test, ts(type = "number"))]
    pub cpu_time_ms: u64,
    pub memory_rss_formatted: String,
    pub memory_virt_formatted: String,
}

/// §145: host hardware/OS profile (legacy `/api/sys` `host` object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SysHost {
    pub os: String,
    pub arch: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub num_cpus: usize,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub total_memory_bytes: Option<u64>,
    pub total_memory_formatted: Option<String>,
}

/// the daemon config and policies. Writes land as `PATCH /settings` later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Settings {
    pub general: SettingsGeneral,
    pub transfer: SettingsTransfer,
}

/// Who renders the desktop tray icon (§6.3 tray takeover). `daemon` is the
/// built-in tray; `client` is the Tauri shell's tray. When `client` is set
/// the daemon hides its built-in tray and reclaims it if the shell's SSE
/// link stays silent for `TRAY_TAKEOVER_RECLAIM_MS`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum TrayOwner {
    #[default]
    Daemon,
    Client,
}

/// How long a claimed (`tray_owner: client`) tray may go without a shell
/// keepalive before the daemon restores the built-in tray (§6.3: 10 s).
pub const TRAY_TAKEOVER_RECLAIM_MS: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SettingsGeneral {
    pub name: String,
    pub advertise: bool,
    pub reconnect: bool,
    pub loopback_only: bool,
    pub overlay_enabled: bool,
    /// §6.3 tray takeover state; read-only on this resource (write via the
    /// `tray_owner` field of `SettingsPatch`).
    #[serde(default)]
    pub tray_owner: TrayOwner,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SettingsTransfer {
    /// Master toggle of the granular auto-accept policy.
    pub auto_accept: bool,
}

// ---- M2d: write requests (transfers / inbox / settings) ----

/// `PATCH /settings`: every field optional; omitted fields stay untouched.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertise: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconnect: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_accept: Option<bool>,
    /// §6.3 tray takeover: `client` hides the built-in tray (the shell owns
    /// the tray surface and must keep SSE + keepalive alive); `daemon`
    /// restores it.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray_owner: Option<TrayOwner>,
}

impl SettingsPatch {
    /// `true` when the patch sets no field.
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.advertise.is_none()
            && self.reconnect.is_none()
            && self.auto_accept.is_none()
            && self.tray_owner.is_none()
    }
}

/// §152: dynamic heartbeat keepalive configuration, mirrored from the
/// runtime `HeartbeatConfig` (interval/deadline in seconds). Lives on
/// `GET /link/heartbeat`; write via `HeartbeatPatch`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HeartbeatConfig {
    pub interval_secs: u64,
    pub deadline_secs: u64,
}

/// §152: `PATCH /link/heartbeat` — every field optional; omitted fields
/// stay untouched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct HeartbeatPatch {
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_secs: Option<u64>,
}

impl HeartbeatPatch {
    /// `true` when the patch sets no field.
    pub fn is_empty(&self) -> bool {
        self.interval_secs.is_none() && self.deadline_secs.is_none()
    }
}

/// §152: sliding-window link quality profile for one peer connection,
/// mirrored from the runtime `PeerLinkQualityDto` field names so the CLI
/// table printer and JSON consumers stay byte-compatible.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LinkQualityPeer {
    pub device_id: String,
    pub name: String,
    pub addr: String,
    pub is_online: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_seen_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub min_rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub max_rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub avg_rtt_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub jitter_ms: Option<f64>,
    pub pings_sent: u64,
    pub pongs_recv: u64,
    pub packet_loss_rate: f64,
    pub grade: String,
    pub samples_count: u64,
    pub connected_uptime_secs: u64,
}

/// §152: the link resource — `GET /api/v1/link` snapshot with the
/// heartbeat config and per-peer quality rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LinkQuality {
    pub heartbeat: HeartbeatConfig,
    pub total_peers: u64,
    pub online_peers: u64,
    pub links: Vec<LinkQualityPeer>,
}

/// §152: `POST /devices/{id}/probe` body — an on-demand multi-ping over
/// the Noise session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct LinkProbeRequest {
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
}

/// §152: probe result — mirrored from the runtime `LinkProbeReport` field
/// names (device_id alias for `peer`; samples inlined as `samples_ms`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LinkProbeReport {
    pub device_id: String,
    pub count: u64,
    pub sent_count: u64,
    pub recv_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub min_rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub max_rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub avg_rtt_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub jitter_ms: Option<f64>,
    pub packet_loss_rate: f64,
    pub samples_ms: Vec<u64>,
    pub grade: String,
}

/// §152: single ping result — mirrored from the runtime `PeerPingReport`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DevicePingReport {
    pub device_id: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub rtt_ms: u64,
    pub path: String,
    pub addr: String,
}

/// §153: per-channel traffic counters — mirrored from the runtime
/// `ChannelTrafficDto` (telemetry.rs) field-for-field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ChannelTraffic {
    #[cfg_attr(test, ts(type = "number"))]
    pub tx_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub tx_frames: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_frames: u64,
}

/// §153: protocol message counters — mirrored from the runtime
/// `ProtocolMessagesDto` field-for-field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProtocolMessages {
    #[cfg_attr(test, ts(type = "number"))]
    pub pings_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub pings_recv: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub pongs_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub pongs_recv: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub notifies_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub notifies_recv: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub clips_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub clips_recv: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub file_offers_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub file_offers_recv: u64,
}

/// §153: `GET /diagnostics/metrics` — unified traffic + protocol telemetry.
/// Field names mirror the legacy `/api/metrics` `TrafficReport` so the CLI
/// printer needs no reshaping; a `PATCH` reset folds into the same GET
/// readback (reset counters all zero, §151 fold pattern).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TrafficTelemetry {
    #[cfg_attr(test, ts(type = "number"))]
    pub uptime_secs: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_tx_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_rx_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_tx_frames: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_rx_frames: u64,
    pub control: ChannelTraffic,
    pub file: ChannelTraffic,
    pub input: ChannelTraffic,
    pub screen: ChannelTraffic,
    pub messages: ProtocolMessages,
    #[cfg_attr(test, ts(type = "number"))]
    pub sessions_established: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub sessions_closed: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub handshakes_failed: u64,
}

/// Single diagnostic check produced by `GET /api/v1/doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DoctorCheck {
    pub id: String,
    pub category: String,
    /// `pass` | `warn` | `fail`.
    pub status: String,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub remediation: Option<String>,
}

/// `GET /api/v1/doctor` — environment, permissions, listeners and mesh self-check report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DoctorReport {
    /// Overall status: `ok` | `warn` | `fail`.
    pub status: String,
    pub pass_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
    pub checks: Vec<DoctorCheck>,
}

/// `GET /api/v1/relay` and `PATCH /api/v1/relay` — self-hosted blind relay config & connection status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RelayStatus {
    pub enabled: bool,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub addr: Option<String>,
    pub has_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub last_error: Option<String>,
}

/// `PATCH /api/v1/relay` — update self-hosted blind relay configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct RelayConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub token: Option<String>,
}

impl RelayConfigPatch {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.addr.is_none() && self.token.is_none()
    }
}

/// `GET /api/v1/airplay` and `POST /api/v1/airplay/start|stop` — AirPlay 2 sidecar status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AirPlayStatus {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub binary_path: Option<String>,
    pub running: bool,
    pub service_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub rtp_port: Option<u16>,
    #[cfg_attr(test, ts(type = "number"))]
    pub frames_rx: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub width: u16,
    #[cfg_attr(test, ts(type = "number"))]
    pub height: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub last_error: Option<String>,
}

/// `POST /api/v1/airplay/start` — optional overrides for the AirPlay 2 sidecar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct AirPlayStartRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub service_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub binary_path: Option<String>,
}

/// Phase of the built-in GitHub Releases auto-updater state machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    Available,
    Downloading,
    Verifying,
    Installing,
    Restarting,
    Deferred,
    UpToDate,
    Error,
}

/// `GET /api/v1/system/update` & `PATCH /api/v1/system/update` — GitHub Releases self-update status and config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct UpdateStatus {
    pub repo: String,
    pub current_version: String,
    pub phase: UpdatePhase,
    pub auto_check: bool,
    pub auto_install: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub check_interval_secs: u64,
    pub can_self_update: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub unsupported_reason: Option<String>,
    pub update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub latest_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub release_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub release_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub active_asset: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_downloaded: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub last_checked_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub last_error: Option<String>,
}

/// `PATCH /api/v1/system/update` — configure background auto-check / auto-install.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct UpdateConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub auto_check: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub auto_install: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub check_interval_secs: Option<u64>,
}

impl UpdateConfigPatch {
    /// `true` when the patch sets no field.
    pub fn is_empty(&self) -> bool {
        self.auto_check.is_none()
            && self.auto_install.is_none()
            && self.check_interval_secs.is_none()
    }
}

/// `POST /api/v1/system/update/check` — check GitHub Releases for updates (latest or explicit tag).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct UpdateCheckRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub tag: Option<String>,
}

/// `POST /api/v1/system/update/apply` — download, verify SHA256SUMS, install, and hot-restart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct UpdateApplyRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub include_shell: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub force: Option<bool>,
}
