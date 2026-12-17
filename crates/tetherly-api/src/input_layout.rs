// SPDX-License-Identifier: Apache-2.0 OR MIT
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LayoutEdge {
    /// Edge of the local display: `left | right | top | bottom`.
    pub edge: String,
    pub peer: Option<String>,
}

/// The layout resource (§4.2 `GET /layout`): the local display rectangle,
/// one entry per configured edge, and the crossing config knobs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Layout {
    pub display: DisplayRect,
    /// `true` while `display` tracks the OS; `false` once pinned through
    /// `PATCH /topology/config` geometry (§221). Send `display_auto: true` in
    /// that PATCH to drop the pin.
    #[serde(default)]
    pub display_auto: bool,
    pub edges: Vec<LayoutEdge>,
    pub config: CrossingConfig,
    pub policy: LayoutPolicy,
}

/// Local display rectangle: virtual-desktop resolution and scale.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DisplayRect {
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
}

/// Crossing knobs for edge switching, straight from the daemon topology.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CrossingConfig {
    /// Push resistance in px before the seat crosses.
    #[cfg_attr(test, ts(type = "number"))]
    pub resistance_px: u32,
    /// Dwell time in ms at the edge before a slow push crosses.
    #[cfg_attr(test, ts(type = "number"))]
    pub delay_ms: u32,
    /// Dead-zone size in px around corners where crossing is locked.
    #[cfg_attr(test, ts(type = "number"))]
    pub corner_lock_size_px: u32,
    /// Whether the seat wraps from the last edge back to the first.
    pub wrap_around: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub redundancy_band_px: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub slow_dwell_ms: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub fast_push_delta_px: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub entry_return_grace_ms: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub remote_speed_percent: u32,
}

/// Topology policy: who may attach and how links form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LayoutPolicy {
    pub enabled: bool,
    pub allow_inbound_control: bool,
    pub auto_link_paired_peers: bool,
}

// ---- §156b: topology domain ----

/// One edge neighbor of the spatial display topology (mirrors the core
/// `EdgeNeighbor`; edge enums folded to lowercase strings per §4.2 style).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TopologyEdgeNeighbor {
    pub peer_id: String,
    /// Edge on the peer's display the local edge connects to: `left | right | top | bottom`.
    pub peer_edge: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub offset: i32,
}

/// The topology resource (§4.2 `GET /topology`): local display rectangle,
/// one neighbor per configured edge, and the crossing config knobs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Topology {
    pub display: DisplayRect,
    /// Keyed by local edge name (`left | right | top | bottom`).
    pub neighbors: Vec<TopologyEdgeNeighbor>,
    /// Local edge the neighbor entry sits on.
    pub neighbor_edges: Vec<String>,
    pub config: CrossingConfig,
    #[cfg_attr(test, ts(type = "number"))]
    pub peer_count: u64,
}

/// A peer's advertised display topology summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerTopologyDto {
    pub peer_id: String,
    pub peer_alias: Option<String>,
    pub display: DisplayRect,
    pub config: CrossingConfig,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
    /// Number of edges the peer has linked (count of its neighbors).
    #[cfg_attr(test, ts(type = "number"))]
    pub neighbors_count: u64,
    /// Neighbor links advertised by this peer, keyed by edge (`left | right | top | bottom`).
    #[serde(default)]
    pub neighbors: Vec<TopologyEdgeNeighbor>,
    /// Edge names linked by this peer.
    #[serde(default)]
    pub neighbor_edges: Vec<String>,
}

/// `GET /topology/peers` — all known peer display topologies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerTopologies {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
    pub peers: Vec<PeerTopologyDto>,
}

/// `POST /topology/links` request: attach a peer to a local display edge.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct TopologyLinkRequest {
    /// Local edge: `left | right | top | bottom`.
    pub edge: String,
    /// Peer target (id, name, or alias).
    pub peer: String,
    /// Peer's edge that faces us; defaults to the geometric opposite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_edge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
    #[serde(default)]
    pub replace_other_edges: bool,
}

/// Report returned when a link or unlink lands (§4.2 style).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TopologyLinkReport {
    /// Local edge affected.
    pub edge: String,
    pub peer_id: String,
    pub peer_edge: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub offset: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub conflict: Option<String>,
}

/// One neighbor edge entry inside `PUT /topology/layout`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct TopologyLayoutEdgeInput {
    /// Local edge: `left | right | top | bottom`.
    pub edge: String,
    /// Peer target (id, name, or alias).
    pub peer: String,
    /// Peer's edge that faces us; defaults to the geometric opposite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_edge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
}

/// `PUT /topology/layout` request: atomically replace all local display edges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct TopologyLayoutPutRequest {
    pub edges: Vec<TopologyLayoutEdgeInput>,
}

/// `PUT /topology/layout` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TopologyLayoutPutReport {
    pub ok: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub neighbors_count: usize,
    pub conflicts: Vec<String>,
    pub message: String,
}

/// `POST /topology/unlinks` request: detach a local display edge.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct TopologyUnlinkRequest {
    pub edge: String,
}

/// `POST /topology/unlinks` report: the edge that was detached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TopologyUnlinkReport {
    pub edge: String,
}

/// `PATCH /topology/config` report: the effective display rect and crossing
/// config after the sparse patch applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TopologyConfigReport {
    pub display: DisplayRect,
    pub config: CrossingConfig,
}

/// `PATCH /topology/config` request: sparse crossing-geometry update.
/// Absent keys keep their current values (§4.2 sparse PATCH semantics).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct TopologyConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resistance_px: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corner_lock_size_px: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_around: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redundancy_band_px: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_dwell_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_push_delta_px: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_return_grace_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_speed_percent: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_factor: Option<f32>,
    /// `true` clears the manual display pin and re-probes the OS (§221).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_auto: Option<bool>,
}

/// Topology governance policy (mirrors the store's `TopologyPolicy`; device
/// types folded to lowercase strings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TopologyPolicy {
    pub enabled: bool,
    pub allow_inbound_control: bool,
    pub auto_link_paired_peers: bool,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    pub allowed_types: Vec<String>,
}

/// `PATCH /topology/policy` request: sparse policy update.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct TopologyPolicyPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_inbound_control: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_link_paired_peers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_groups: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_types: Option<Vec<String>>,
    /// When true, clears the allowed_groups/tags/types filter lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear_filters: Option<bool>,
}

/// `POST /topology/sync` report: sync requests and broadcasts dispatched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TopologySyncReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub sync_requests_sent: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub broadcasts_sent: u64,
}

// ---- §165b: input tunnel domain ----

/// One active input-tunnel session (legacy `ActiveInputTunnelSession`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveInputSessionDto {
    pub session_id: String,
    pub peer_id: String,
    /// `InputTunnelRole` snake_case string (`controller`/`target`).
    pub role: String,
    #[cfg_attr(test, ts(optional))]
    pub requested_edge: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub entry_x: Option<i32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub entry_y: Option<i32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub capture_width: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub capture_height: Option<u32>,
    #[cfg_attr(test, ts(type = "number"))]
    pub pre_arm_epoch: u64,
}

/// `GET /input` report — input sharing status (legacy `InputStatusReport`
/// with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputStatus {
    pub channel_open: bool,
    /// `CursorSeat` snake_case string (`local`/`remote`).
    pub seat: String,
    #[cfg_attr(test, ts(optional))]
    pub active_peer: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub applied: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub dropped: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_buttons: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_wheel: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_keys: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub tx_buttons: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_moves_coalesced: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_burst_max: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_apply_last_us: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_apply_max_us: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub tx_moves_coalesced: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub capture_coalesced: u64,
    #[serde(default)]
    pub inject_degraded: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub inject_last_us: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub inject_max_us: u64,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number"))]
    pub inject_coalesced: u64,
}

/// One input-engine decision ring entry (legacy `InputTraceEntry`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputTraceEntryDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub ts_ms: u64,
    pub kind: String,
    pub detail: String,
}

/// `GET /input/trace` report (legacy `InputTraceReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputTrace {
    pub seat: String,
    pub channel_open: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub capacity: usize,
    pub entries: Vec<InputTraceEntryDto>,
}

/// `POST /input/start` + `POST /input/stop` control report
/// (legacy `InputControlReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputControl {
    pub action: String,
    pub seat: String,
    pub channel_open: bool,
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `GET /input/tunnel` report (legacy `InputTunnelStatusReport` folded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputTunnelStatus {
    pub active: bool,
    #[cfg_attr(test, ts(optional))]
    pub session: Option<ActiveInputSessionDto>,
    pub policy: InputPolicyDto,
    pub accessibility_trusted: bool,
    pub capture_active: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /input/tunnel/attach` + `POST /input/tunnel/release` decision
/// report (legacy `InputTunnelDecisionReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputTunnelDecision {
    pub action: String,
    #[cfg_attr(test, ts(optional))]
    pub session_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer_id: Option<String>,
    /// `InputTunnelRole` snake_case string.
    #[cfg_attr(test, ts(optional))]
    pub role: Option<String>,
    pub message: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// GET/PATCH `/input/gesture`: the four-finger gesture map (gesture →
/// intent) plus the Windows app-switch injection mode. PATCH is sparse —
/// absent fields stay; unknown values are rejected by the daemon with a
/// validation error naming the legal set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct GestureMapDto {
    /// `GestureAction` snake_case strings per physical gesture.
    pub swipe4_left: String,
    pub swipe4_right: String,
    pub swipe4_up: String,
    pub swipe4_down: String,
    /// Windows app-switch injection shape: `per_swipe` (each swipe commits
    /// one Alt+Tab switch) or `sticky_chord` (Alt held across swipes, Tab
    /// tapped per swipe, committed on pause).
    pub app_switch_mode: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct GestureMapPatch {
    #[cfg_attr(test, ts(optional))]
    pub swipe4_left: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub swipe4_right: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub swipe4_up: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub swipe4_down: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub app_switch_mode: Option<String>,
}

/// The input-tunnel governance policy as one flat resource
/// (legacy `InputTunnelPolicy` with enums folded to strings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputPolicyDto {
    pub enabled: bool,
    pub allow_inbound_control: bool,
    pub allow_keyboard: bool,
    pub allow_mouse: bool,
    pub hotkey_release_enabled: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub idle_timeout_secs: u32,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
    #[cfg_attr(test, ts(optional))]
    pub keymap: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub edge: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub wheel_speed: f64,
    #[serde(default = "default_lock_mode_str")]
    pub lock_mode: String,
    #[serde(default = "default_crossing_modifier_str")]
    pub crossing_modifier: String,
    #[serde(default)]
    pub auto_lock_fullscreen: bool,
}

fn default_lock_mode_str() -> String {
    "outbound_only".to_string()
}

fn default_crossing_modifier_str() -> String {
    "none".to_string()
}

/// `PATCH /input/policy` body: sparse policy fields (absent stays; the
/// `clear_filters` sweep wipes all three allow-lists in one call).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct InputPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_inbound_control: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_keyboard: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_mouse: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub hotkey_release_enabled: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub idle_timeout_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub keymap: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub edge: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub wheel_speed: Option<f64>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub lock_mode: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub crossing_modifier: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub auto_lock_fullscreen: Option<bool>,
}

/// `POST /input/lock` request body: lock, unlock, or toggle local input lock.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct InputLockRequest {
    #[cfg_attr(test, ts(optional))]
    pub locked: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub toggle: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub mode: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub duration_secs: Option<u64>,
}

/// `GET` / `POST /input/lock` status report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputLockStatus {
    pub locked: bool,
    pub manual_locked: bool,
    pub fullscreen_locked: bool,
    pub lock_mode: String,
    #[cfg_attr(test, ts(optional))]
    pub lock_reason: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub expires_at_ms: Option<u64>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub remaining_secs: Option<u64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /input/jump` request body: jump directly to a peer or cycle next peer.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct InputJumpRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub next: Option<bool>,
}

/// `POST /input/jump` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InputJumpReport {
    pub ok: bool,
    pub action: String,
    pub seat: String,
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    pub message: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// Per-device direct jump hotkey binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct PeerHotkeyBindingDto {
    pub peer_id: String,
    pub chord: String,
}

/// OS registration conflict reported when binding a global hotkey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HotkeyConflictDto {
    pub action: String,
    pub chord: String,
    pub reason: String,
}

/// `GET` / `PATCH /input/hotkeys` global hotkeys configuration and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HotkeysConfigDto {
    #[cfg_attr(test, ts(optional))]
    pub toggle_lock: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub emergency_reclaim: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub switch_next_peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub sync_clipboard: Option<String>,
    pub peer_jumps: Vec<PeerHotkeyBindingDto>,
    pub conflicts: Vec<HotkeyConflictDto>,
    #[cfg_attr(test, ts(optional))]
    pub secure_input_holder: Option<String>,
    pub hooks_active: bool,
}

/// `PATCH /input/hotkeys` sparse update (`""` clears a binding).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct HotkeysConfigPatch {
    #[cfg_attr(test, ts(optional))]
    pub toggle_lock: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub emergency_reclaim: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub switch_next_peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub sync_clipboard: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer_jumps: Option<Vec<PeerHotkeyBindingDto>>,
    #[cfg_attr(test, ts(optional))]
    pub reset_defaults: Option<bool>,
}

/// `POST /input/hotkeys/suspend` body (`0` resumes immediately).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct HotkeysSuspendRequest {
    #[cfg_attr(test, ts(type = "number"))]
    pub suspend_ms: u64,
}

/// `POST /input/hotkeys/suspend` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HotkeysSuspendReport {
    pub suspended: bool,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub until_ms: Option<u64>,
}

/// `POST /input/tunnel/attach` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct InputAttachRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub edge: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub x: Option<i32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub y: Option<i32>,
}

/// `POST /input/tunnel/release` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct InputReleaseRequest {
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

/// `POST /input/start` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct InputStartRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
}

/// `POST /api/v1/remote/session/start` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionStartRequest {
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub preset: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub embedded_viewer: Option<bool>,
}

/// `POST /api/v1/remote/session/stop` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionStopRequest {
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

/// `PATCH /api/v1/remote/session/preset` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionPresetRequest {
    #[cfg_attr(test, ts(optional))]
    pub preset: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub codec: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub scale_pct: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub fps: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub bitrate_kbps: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub profile: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub qp_max: Option<u8>,
    #[cfg_attr(test, ts(optional))]
    pub keymap: Option<String>,
}

/// One input action forwarded over an active remote desktop session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemoteInputItem {
    Move {
        #[cfg_attr(test, ts(type = "number"))]
        x: i32,
        #[cfg_attr(test, ts(type = "number"))]
        y: i32,
    },
    Button {
        mask: u8,
        down: bool,
    },
    Wheel {
        dx: i16,
        dy: i16,
    },
    Key {
        code: u16,
        down: bool,
        #[cfg_attr(test, ts(optional))]
        mods: Option<u8>,
    },
    Text {
        text: String,
    },
    ReleaseAll,
    Touch {
        pointer_id: u8,
        action: u8,
        #[cfg_attr(test, ts(type = "number"))]
        x: i32,
        #[cfg_attr(test, ts(type = "number"))]
        y: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        pressure: Option<u16>,
    },
    DeviceAction {
        action: u8,
    },
}

/// `POST /api/v1/remote/session/input` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionInputRequest {
    pub events: Vec<RemoteInputItem>,
}

/// `POST /api/v1/remote/session/input` reply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RemoteSessionInputReport {
    pub ok: bool,
    pub sent: u32,
}

/// `GET/POST /api/v1/remote/session` status & report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RemoteSessionStatus {
    pub ok: bool,
    pub active: bool,
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub screen_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub screen_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub viewer_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub keymap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub rtt_ms: Option<u32>,
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_frames: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rx_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "string"))]
    pub stream_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub direction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub allow_control: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub peer_platform: Option<String>,
    pub message: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}
