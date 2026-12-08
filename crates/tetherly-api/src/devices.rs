// SPDX-License-Identifier: Apache-2.0 OR MIT
use crate::*;
use serde::{Deserialize, Serialize};

/// How a live device is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum LinkPath {
    Lan,
    Overlay,
    Relay,
}

/// One device this node knows about: trusted, live, discovered or blocked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Device {
    pub id: String,
    /// Best display name: live name, else discovered name, else alias, else id.
    pub name: String,
    pub alias: Option<String>,
    pub platform: Option<String>,
    pub device_type: String,
    pub online: bool,
    pub trusted: bool,
    pub blocked: bool,
    pub path: Option<LinkPath>,
    pub addr: Option<String>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub rtt_ms: Option<u64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub last_seen_ms: Option<u64>,
    pub caps: Vec<String>,
    pub features: Vec<String>,
    pub tags: Vec<String>,
    /// PeerProfile group (§144): the CLI peers inventory and SPA group-by
    /// view; `None` when the device has no profile or no group set.
    pub group: Option<String>,
    /// Why the device is blocked (§151): the CLI blocked inventory and SPA
    /// blocklist; `None` when the device is not blocked or was blocked
    /// without a reason.
    #[cfg_attr(test, ts(optional))]
    pub block_reason: Option<String>,
}

/// §154: `POST /pairing/dial` body — dial a peer by direct address or a
/// discovered name/id, optionally priming the pairing PIN first. Exactly one
/// of `addr`/`peer` must be set; the empty-request shape is a handler 400.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct DialRequest {
    pub addr: Option<String>,
    pub peer: Option<String>,
    pub pin: Option<String>,
}

/// §154: dial result — mirrored from the legacy `/api/dial` reply shape
/// (`{ok, addr}`) so CLI consumers are unchanged; `addr` is the resolved
/// socket the session actually dialed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DialReport {
    pub ok: bool,
    pub addr: String,
}

/// `PATCH /devices/{id}`: only the fields present change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct DevicePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub tags: Option<Vec<String>>,
}

impl DevicePatch {
    pub fn is_empty(&self) -> bool {
        self.alias.is_none() && self.tags.is_none()
    }
}

/// `POST /devices/{id}/connect`: optional explicit `ip:port` to dial.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct ConnectRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub addr: Option<String>,
}

/// `POST /devices/{id}/block`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct BlockRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

/// The local pairing PIN (`GET`/`POST /pairing/pin`). Fetched on demand,
/// never pushed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PinGrant {
    pub pin: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub expires_in_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub pair_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub addrs: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub relay_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub device_id: Option<String>,
}

// ---- §156a: profiles domain ----

/// One peer metadata profile (mirrors the runtime `PeerProfile` field-for-field
/// so the CLI printers need no reshaping).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerProfileDto {
    pub device_id: String,
    pub device_type: String,
    pub tags: Vec<String>,
    pub group: Option<String>,
    pub notes: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub updated_ms: u64,
}

/// `GET /profiles` — the full profile table, optionally filtered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerProfiles {
    pub total: usize,
    pub profiles: Vec<PeerProfileDto>,
}

/// `PATCH /profiles/{id}` — the updatable profile fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct PeerProfilePatch {
    #[cfg_attr(test, ts(optional))]
    pub device_type: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub tags: Option<Vec<String>>,
    /// JSON string sets the group; JSON `null` clears it; absent leaves it
    /// untouched (`Patch` distinguishes null from absent — a bare
    /// `Option<Option<T>>` collapses both to "untouched" because serde's
    /// outer `visit_none` fires before the inner type sees the null).
    #[cfg_attr(test, ts(optional, type = "string | null"))]
    #[serde(default)]
    pub group: Patch<String>,
    /// Same three-state semantics as `group`.
    #[cfg_attr(test, ts(optional, type = "string | null"))]
    #[serde(default)]
    pub notes: Patch<String>,
}

impl PeerProfilePatch {
    /// `true` when the patch sets no field.
    pub fn is_empty(&self) -> bool {
        self.device_type.is_none()
            && self.tags.is_none()
            && matches!(self.group, Patch::Leave)
            && matches!(self.notes, Patch::Leave)
    }
}

/// `PATCH /profiles/{id}` readback: the resolved device and its post-patch
/// profile (§151 fold pattern — the legacy `ok`/`message` flags fold away).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerProfileUpdated {
    pub device_id: String,
    pub profile: PeerProfileDto,
}

/// `PATCH /caps` request — capability feature flags to enable/disable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct CapsUpdate {
    #[serde(default)]
    pub enable: Vec<String>,
    #[serde(default)]
    pub disable: Vec<String>,
}

/// `GET /caps` and `PATCH /caps` readback — local node capability report
/// (mirrors the runtime `LocalCapsReport`; the legacy `ok` flag folds away).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LocalCaps {
    pub device_id: String,
    pub caps: Vec<String>,
    pub features: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub file_port: u16,
    #[cfg_attr(test, ts(type = "number"))]
    pub input_port: u16,
    #[cfg_attr(test, ts(type = "number"))]
    pub screen_port: u16,
}

/// Capability profile for one peer (mirrors the runtime `PeerCapsDto`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerCaps {
    pub device_id: String,
    pub name: String,
    pub alias: Option<String>,
    pub caps: Vec<String>,
    pub features: Vec<String>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub file_port: Option<u16>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub input_port: Option<u16>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub screen_port: Option<u16>,
    pub online: bool,
}

// ---- §156b: routes / network domain ----

/// One cached physical addressing route (mirrors the runtime `RouteEntryDto`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RouteEntryDto {
    pub device_id: String,
    pub addr: String,
    pub alias: Option<String>,
    pub name: Option<String>,
    pub online: bool,
    pub trusted: bool,
}

/// `GET /routes` — all cached physical addressing routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Routes {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
    pub routes: Vec<RouteEntryDto>,
}

/// `POST /routes` request: pin a peer to a physical socket address.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct RouteSetRequest {
    /// Peer target (id, name, or alias).
    pub peer: String,
    pub addr: String,
}

/// Report returned after a route add/remove (mirrors `RouteMutateReport`;
/// `ok` folded away, `action` kept for the CLI printer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RouteMutateReport {
    pub device_id: String,
    pub addr: Option<String>,
    /// `added | removed`.
    pub action: String,
}

/// One network interface probe row (mirrors the runtime `IfaceReportDto`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct IfaceReport {
    pub iface: String,
    pub ip: String,
    pub listen: bool,
    pub reason: Option<String>,
}

/// EasyTier overlay sidecar status (mirrors the runtime report).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct OverlayStatus {
    pub enabled: bool,
    pub present: bool,
    pub source: String,
    pub local_ips: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub peer_count: u64,
    pub peers: Vec<String>,
}

/// `GET /net` — network interfaces and overlay status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Network {
    pub interfaces: Vec<IfaceReport>,
    pub overlay: OverlayStatus,
}

/// `POST /net/refresh` report — rescan + overlay probe results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NetworkRefreshReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub ifaces_scanned: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub ifaces_listening: u64,
    pub overlay_present: bool,
    pub overlay_source: String,
    pub overlay_local_ips: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub overlay_peers_count: u64,
}

// ---- §160: discovery / daemon lifecycle domain ----

/// One peer discovered on the LAN via mDNS beacons (mirrors the runtime
/// `DiscoveredPeerDto`; the legacy `ok` envelope folds away).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub name: String,
    pub addrs: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub port: u16,
    pub fp: Option<String>,
    pub caps: Vec<String>,
    pub is_trusted: bool,
    pub is_online: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_seen_ms: u64,
}

/// `GET /discovery` — all peers discovered on the local network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Discovery {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
    pub peers: Vec<DiscoveredPeer>,
}

/// `POST /discovery/rescan` report: a fresh mDNS sweep was started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DiscoveryRescanReport {
    pub message: String,
}

/// `POST /system/restart` request: optional replacement binary and a delay
/// before the restart fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct DaemonRestartRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub delay_ms: Option<u64>,
}

/// `POST /system/restart` report (legacy `ok`/`message` folded; the action
/// string keeps the legacy value).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DaemonRestartReport {
    pub action: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub old_pid: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub new_pid: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /system/shutdown` report: the shutdown was scheduled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DaemonShutdownReport {
    pub status: String,
}
