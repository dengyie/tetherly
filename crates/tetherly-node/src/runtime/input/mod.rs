// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input-tunnel policy, sessions and cursor crossing.

use super::*;
use crate::events::UiEvent;
use crate::store::{save_input_policy, DeviceType, InputTunnelPolicy};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
#[allow(unused_imports)]
use tetherly_core::drag::DRAG_HOP_CAP;
use tetherly_core::frame::InnerFrame;
#[cfg(test)]
use tetherly_core::DisplayRect;
use tetherly_core::{
    map_edge_exit_to_entry, CoreError, CursorSeat, DeviceId, DisplayEdge, InputClient, InputEvent,
    InputKind, InputSink, InputTunnelHeartbeatFrame, InputTunnelReleaseFrame,
    InputTunnelRequestFrame, InputTunnelRespFrame, InputTunnelRole, InputTunnelValidator,
    MemorySink, RemoteSessionCloseFrame, RemoteSessionRejectReason, RemoteSessionRequestFrame,
    RemoteSessionRespFrame, RemoteSessionStateMachine, ScreenEdge, ScreenState,
};
use tetherly_net::session::{accept_session, dial_session, ActiveSession};
use tokio::sync::mpsc;
use tracing::{info, warn};
/// Return/hop edge masks and remote screen dimensions for a peer.
pub(super) type RemoteTopologyMasks = (u8, u8, [Option<ScreenEdge>; 4], Option<(i32, i32)>);

/// Monotonic generation counter for outbound input channels.
pub(super) static INPUT_CHANNEL_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
/// Monotonic generation counter for inbound per-peer input client tasks.
pub(super) static INPUT_CLIENT_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Monotonic epoch for pre-armed input tunnel grants. Bumped on every
/// grant construction (controller pre-arm AND target accept) so a stale
/// channel pump can tell its own grant from a newer one (see
/// `ActiveInputTunnelSession::pre_arm_epoch`).
pub(super) static INPUT_PRE_ARM_EPOCH: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Last Secure Event Input warning: (holder pid, unix ms). One banner per
/// holder per [`SECURE_INPUT_REWARN_MS`], so crossing back and forth while
/// an app keeps it on does not spam Notification Center.
pub(super) static SECURE_INPUT_WARNED: std::sync::Mutex<Option<(i32, u64)>> =
    std::sync::Mutex::new(None);
pub(super) const SECURE_INPUT_REWARN_MS: u64 = 60_000;

/// Whether a remote-seat entry under Secure Event Input held by `pid`
/// should raise the banner, given the last warning.
pub(super) fn should_warn_secure_input(last: Option<(i32, u64)>, pid: i32, now_ms: u64) -> bool {
    !matches!(last, Some((p, t)) if p == pid && now_ms.saturating_sub(t) < SECURE_INPUT_REWARN_MS)
}

pub(super) fn secure_input_banner_body(holder_name: &str) -> String {
    let who = if holder_name.is_empty() {
        "某个应用".to_string()
    } else {
        format!("「{holder_name}」")
    };
    format!("{who}开启了 macOS 安全输入，键盘会继续输入到 Mac。请关闭其密码框，或退出/重启该应用。")
}

pub(super) fn next_pre_arm_epoch() -> u64 {
    INPUT_PRE_ARM_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

/// Active virtual input tunnel session metadata.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ActiveInputTunnelSession {
    pub session_id: String,
    pub peer_id: String,
    pub role: InputTunnelRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_edge: Option<DisplayEdge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_height: Option<u32>,
    pub started_at_ms: u64,
    pub last_activity_ms: u64,
    /// Monotonic pre-arm generation. `input_tunnel_attach` bumps this when
    /// it overwrites the grant slot; a dying channel pump captured the
    /// epoch it started under, and its teardown may only release a grant
    /// whose epoch matches. Without this, a takeover's fresh pre-arm is
    /// released by the OLD pump's "peer session gone" teardown — the peer's
    /// ACCEPTED resp then finds no armed session and the takeover dead-ends
    /// (production 2026-11-11 23:47 race + phase3 m3_* 2026-11-11).
    #[serde(default)]
    pub pre_arm_epoch: u64,
}

/// Active ADR-138 remote desktop session metadata (controller or target side).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ActiveRemoteSessionState {
    pub session_id: String,
    pub peer_id: String,
    pub role: InputTunnelRole,
    #[serde(default)]
    pub direction: tetherly_core::RemoteSessionDirection,
    #[serde(default)]
    pub allow_control: bool,
    /// Host physical resolution — the viewer's viewport mapping baseline.
    pub screen_width: u32,
    pub screen_height: u32,
    pub started_at_ms: u64,
    pub last_activity_ms: u64,
}

/// One remote session slot: metadata plus its pure state machine. Stored in
/// `Shared.remote_session` (single slot — at most one session per node).
#[derive(Debug, Clone)]
pub struct RemoteSessionState {
    pub state: ActiveRemoteSessionState,
    pub machine: RemoteSessionStateMachine,
    /// True when the controller is an embedded WebView window (input comes from
    /// DOM events via `remote_session_input`, decoupled from physical roaming).
    pub embedded: bool,
}

/// Dedicated outbound `45719` channel and sequence state for an embedded Remote
/// Desktop session (`embedded = true`), completely isolated from physical
/// edge-roaming (`input_out`, `active_input_tunnel`, `input_engine`).
pub(crate) struct RemoteSessionInputChannel {
    pub(crate) gen_id: u64,
    pub(crate) peer_id: DeviceId,
    #[allow(dead_code)]
    pub(crate) peer_addr: SocketAddr,
    pub(crate) tx: mpsc::Sender<InnerFrame>,
    pub(crate) next_seq: u64,
    pub(crate) rem_x: i32,
    pub(crate) rem_y: i32,
    pub(crate) wheel_rem_x: f64,
    pub(crate) wheel_rem_y: f64,
}

impl std::ops::Deref for RemoteSessionState {
    type Target = ActiveRemoteSessionState;
    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

/// Comprehensive status report of virtual peripheral sharing and input tunneling.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct InputTunnelStatusReport {
    pub ok: bool,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<ActiveInputTunnelSession>,
    pub policy: InputTunnelPolicy,
    #[serde(default)]
    pub accessibility_trusted: bool,
    #[serde(default)]
    pub capture_active: bool,
    pub timestamp_ms: u64,
}

/// Decision report when attaching or releasing an input tunnel session.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct InputTunnelDecisionReport {
    pub ok: bool,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<InputTunnelRole>,
    pub message: String,
    pub timestamp_ms: u64,
}

/// Governance policy report for virtual peripheral sharing and input tunneling.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct InputTunnelPolicyReport {
    pub ok: bool,
    pub policy: InputTunnelPolicy,
    pub message: String,
}

/// Partial update payload for input tunnel policy.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct InputTunnelPolicyUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_inbound_control: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_keyboard: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_mouse: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey_release_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_groups: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_types: Option<Vec<DeviceType>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keymap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wheel_speed: Option<f64>,
}

/// Comprehensive status report for input sharing (mouse & keyboard).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct InputStatusReport {
    pub ok: bool,
    pub channel_open: bool,
    pub seat: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_peer: Option<String>,
    /// v0.2.31 apply counters (Target side): frames applied to the sink and
    /// frames dropped by the seq monotonic check since process start.
    #[serde(default)]
    pub applied: u64,
    #[serde(default)]
    pub dropped: u64,
    /// Inbound Button / Wheel / Key frames received (Target side).
    #[serde(default)]
    pub rx_buttons: u64,
    #[serde(default)]
    pub rx_wheel: u64,
    #[serde(default)]
    pub rx_keys: u64,
    /// Button frames this node pushed as Controller.
    #[serde(default)]
    pub tx_buttons: u64,
    #[serde(default)]
    pub rx_moves_coalesced: u64,
    #[serde(default)]
    pub rx_burst_max: u64,
    #[serde(default)]
    pub rx_apply_last_us: u64,
    #[serde(default)]
    pub rx_apply_max_us: u64,
    #[serde(default)]
    pub tx_moves_coalesced: u64,
    #[serde(default)]
    pub capture_coalesced: u64,
    #[serde(default)]
    pub inject_degraded: bool,
    #[serde(default)]
    pub inject_last_us: u64,
    #[serde(default)]
    pub inject_max_us: u64,
    #[serde(default)]
    pub inject_coalesced: u64,
}

/// Capacity of the input-engine decision ring behind `GET /api/input/trace`.
/// 64 entries cover several roaming stints (a stint is ~6 decisions:
/// crossing, park warp, seat change, return seat change, release, kick).
pub const INPUT_TRACE_CAP: usize = 64;

/// One input-engine decision (v0.2.30). `kind` is a short stable token
/// (`crossing`, `park_warp`, `seat`, `release`, `rescue`, `reconcile`,
/// `attach_kick`, `apply_enter`, `push_enter`, `push_clamp`; v0.2.31 adds
/// `push_button`, `apply_button`, `apply_reject`, `pump_exit`,
/// `channel_open`, `zone_gate`); `detail` is free text for the operator.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct InputTraceEntry {
    pub ts_ms: u64,
    pub kind: String,
    pub detail: String,
}

/// `GET /api/input/trace` report: current seat/channel plus the decision
/// ring, oldest first.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct InputTraceReport {
    pub ok: bool,
    pub seat: String,
    pub channel_open: bool,
    pub capacity: usize,
    pub entries: Vec<InputTraceEntry>,
}

/// Control result report for input sharing actions (start, stop).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct InputControlReport {
    pub ok: bool,
    pub action: String,
    pub seat: String,
    pub channel_open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    pub timestamp_ms: u64,
}

/// Composite sink combining in-memory CI telemetry snapshotting with real OS injection.
/// All input operations (including release_all_inputs flushes on Leave, Enter, boundary return,
/// and peer disconnect) are executed synchronously against both the memory observer and the
/// physical platform driver.
#[derive(Clone)]
pub(super) struct DualInputSink {
    memory: MemorySink,
    real: Option<Arc<Mutex<dyn InputSink>>>,
}

impl DualInputSink {
    pub(super) fn new(real: Option<Arc<Mutex<dyn InputSink>>>) -> Self {
        Self {
            memory: MemorySink::default(),
            real,
        }
    }

    pub(super) fn memory(&self) -> &MemorySink {
        &self.memory
    }
}

impl InputSink for DualInputSink {
    fn move_abs(&mut self, x: i32, y: i32) {
        self.memory.move_abs(x, y);
        if let Some(r) = &self.real {
            if let Ok(mut sink) = r.lock() {
                sink.move_abs(x, y);
            }
        }
    }

    fn button(&mut self, mask: u8, down: bool) {
        self.memory.button(mask, down);
        if let Some(r) = &self.real {
            if let Ok(mut sink) = r.lock() {
                sink.button(mask, down);
            }
        }
    }

    fn wheel(&mut self, dx: i16, dy: i16) {
        self.memory.wheel(dx, dy);
        if let Some(r) = &self.real {
            if let Ok(mut sink) = r.lock() {
                sink.wheel(dx, dy);
            }
        }
    }

    fn key(&mut self, code: u16, down: bool, mods: u8) {
        self.memory.key(code, down, mods);
        if let Some(r) = &self.real {
            if let Ok(mut sink) = r.lock() {
                sink.key(code, down, mods);
            }
        }
    }

    fn unicode(&mut self, codepoint: u32) {
        self.memory.unicode(codepoint);
        if let Some(r) = &self.real {
            if let Ok(mut sink) = r.lock() {
                sink.unicode(codepoint);
            }
        }
    }

    fn set_target_monitor_rect(&mut self, rect: Option<(i32, i32, u32, u32)>) {
        self.memory.set_target_monitor_rect(rect);
        if let Some(r) = &self.real {
            if let Ok(mut sink) = r.lock() {
                sink.set_target_monitor_rect(rect);
            }
        }
    }
}

mod capture;
mod client_pump;
mod crossing;
mod lock_hotkeys;
mod reverse;
mod server_pump;
mod session;
#[cfg(test)]
mod tests;
mod tunnel;

pub use lock_hotkeys::InputLockSnapshot;

impl Node {
    pub(super) fn policy_keymap_name(&self) -> Option<String> {
        // ADR-138: while a non-embedded full-grab remote session owns physical
        // input on the controller side, the host's suggested preset wins over
        // the local operator policy. Embedded RD uses its own DOM input stream
        // and must never alter physical roaming keymaps.
        if self.remote_session_locks_local_roaming() {
            if let Some(km) = self
                .shared
                .remote_session_keymap
                .lock()
                .expect("rs_keymap")
                .clone()
            {
                return Some(km);
            }
        }
        self.shared
            .input_policy
            .lock()
            .expect("input_policy")
            .keymap
            .clone()
    }

    pub(super) fn policy_wheel_speed(&self) -> f64 {
        self.shared
            .input_policy
            .lock()
            .expect("input_policy")
            .wheel_speed
    }

    /// macOS Secure Event Input withholds keyboard events from every event
    /// tap while the mouse keeps flowing: the peer's cursor moves but each
    /// keystroke lands in the Mac's frontmost app. Run asynchronously after a
    /// brief focus-handoff settle window so the focus sink can release
    /// frontmost-held Secure Event Input before checking; if a background
    /// holder still locks it, warn via log, trace, and system toast.
    pub(super) fn schedule_keyboard_blocked_check(&self) {
        if cfg!(test) || !cfg!(target_os = "macos") {
            return;
        }
        let node = self.clone_handle();
        std::thread::Builder::new()
            .name("secure-input-check".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(120));
                if node.input_engine_seat() == CursorSeat::Remote && node.is_keyboard_armed() {
                    node.warn_if_keyboard_blocked();
                }
            })
            .ok();
    }

    pub(super) fn warn_if_keyboard_blocked(&self) {
        // Unit tests enter the remote seat on a real Mac; never query or
        // raise a banner there.
        if cfg!(test) {
            return;
        }
        let Some(holder) = crate::platform::secure_input_holder() else {
            return;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let fire = {
            let mut last = SECURE_INPUT_WARNED.lock().expect("secure input warned");
            let fire = should_warn_secure_input(*last, holder.pid, now);
            if fire {
                *last = Some((holder.pid, now));
            }
            fire
        };
        warn!(
            pid = holder.pid,
            app = %holder.name,
            banner = fire,
            "keyboard not forwarded: macOS Secure Event Input is on"
        );
        self.trace_input(
            "secure_input",
            format!("pid={} app={}", holder.pid, holder.name),
        );
        // Always raise a rate-limited system toast even if routine desktop banners
        // are disabled: silent loss of keyboard forwarding is a critical fault.
        if fire {
            crate::platform::show_system_toast(
                "Tetherly：键盘无法转发",
                &secure_input_banner_body(&holder.name),
            );
        }
    }

    /// CAS the ghost-roam attach mutex. `true` means the caller owns the
    /// attach and MUST clear `input_attaching` when its spawned task
    /// settles; `false` means another attach (drive kick or watcher
    /// auto-attach) is already in flight — skip, its pre-arm will serve.
    pub(super) fn kick_attach(&self, _peer: &DeviceId) -> bool {
        self.claim_attach()
    }

    pub(super) fn claim_attach(&self) -> bool {
        self.shared
            .input_attaching
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
    }

    /// When a hub node has multiple neighbors in `topology_layout.neighbors`
    /// (e.g. `right -> laptop-win` AND `bottom -> mac-local`) and no single-edge
    /// `input_policy.edge` override, detect which live neighbor boundary the
    /// local cursor `(x, y)` is currently approaching so `drive_input_delta`
    /// can switch the pre-armed outbound channel/grant to that neighbor.
    pub(super) fn approaching_topology_neighbor(
        &self,
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        width: i32,
        height: i32,
    ) -> Option<(DisplayEdge, DeviceId)> {
        const APPROACH_BAND_PX: i32 = 64;
        if width <= 0 || height <= 0 {
            return None;
        }
        let embedded_rd_peer = self.embedded_remote_session_peer();
        let layout = self.shared.topology_layout.lock().expect("topology_layout");
        if layout.neighbors.is_empty() {
            return None;
        }
        let live = self.shared.live.lock().expect("live");
        let candidates: [(DisplayEdge, bool, i32); 4] = [
            (
                DisplayEdge::Right,
                x >= width.saturating_sub(APPROACH_BAND_PX) && dx >= 0,
                (width.saturating_sub(1) - x).max(0),
            ),
            (
                DisplayEdge::Left,
                x <= APPROACH_BAND_PX && dx <= 0,
                x.max(0),
            ),
            (
                DisplayEdge::Bottom,
                y >= height.saturating_sub(APPROACH_BAND_PX) && dy >= 0,
                (height.saturating_sub(1) - y).max(0),
            ),
            (DisplayEdge::Top, y <= APPROACH_BAND_PX && dy <= 0, y.max(0)),
        ];
        let mut best: Option<(i32, DisplayEdge, DeviceId)> = None;
        for (edge, matched, dist) in candidates {
            if !matched {
                continue;
            }
            let Some(n) = layout.neighbors.get(&edge) else {
                continue;
            };
            if embedded_rd_peer.as_deref() == Some(n.peer_id.as_str()) {
                continue;
            }
            let Ok(id) = DeviceId::parse(&n.peer_id) else {
                continue;
            };
            if !live.contains_key(&id) {
                continue;
            }
            if best.as_ref().is_none_or(|(b_dist, _, _)| dist < *b_dist) {
                best = Some((dist, edge, id));
            }
        }
        best.map(|(_, edge, id)| (edge, id))
    }

    /// Resolve the peer a self-heal dial should target. Same priority chain
    /// as the watcher reconnect: the tunnel session's peer, then the
    /// topology neighbor on our configured edge, then any live topology
    /// neighbor, then the single live peer.
    pub(super) fn reconnect_target_peer(&self) -> Option<DeviceId> {
        self.configured_roaming_target().map(|(id, _)| id)
    }

    /// Best-effort platform string for the current input peer (from the live
    /// peer table), used by the `auto` keymap profile to detect same-OS
    /// pairs where remapping must be `identity`.
    pub(super) fn input_peer_platform(&self) -> Option<String> {
        let peer = self.shared.input_peer.lock().ok()?.clone()?;
        let id = tetherly_core::DeviceId::parse(peer.as_str()).ok()?;
        self.shared
            .live
            .lock()
            .ok()?
            .get(&id)
            .map(|p| p.platform.clone())
            .or_else(|| self.shared.peer_platforms.lock().ok()?.get(&id).cloned())
    }

    /// Append one decision to the input-engine trace ring (drops the oldest
    /// past [`INPUT_TRACE_CAP`]). Cheap: one short lock, no allocation
    /// beyond the entry itself; callers are per-decision, never per-frame.
    /// Whether `peer` advertised the fine input grid
    /// (`inputunits=<SCREEN_UNITS>`) in its last CapsUpdate.
    pub(crate) fn peer_supports_fine_input(&self, peer: &DeviceId) -> bool {
        let want = tetherly_core::input_units_cap();
        self.shared
            .live
            .lock()
            .expect("live")
            .get(peer)
            .is_some_and(|live| live.caps.contains(&want))
    }

    pub(crate) fn trace_input(&self, kind: &'static str, detail: impl Into<String>) {
        let entry = InputTraceEntry {
            ts_ms: self.shared.clock.unix_ms(),
            kind: kind.to_string(),
            detail: detail.into(),
        };
        // Mirror to the file log at debug under its own target: off by
        // default, switched on live with
        // `POST /api/log/level {"filter":"…,tetherly::input_trace=debug","revert_after_secs":600}`
        // so a field repro survives beyond the 64-entry in-memory ring.
        tracing::debug!(
            target: "tetherly::input_trace",
            kind = entry.kind.as_str(),
            detail = %entry.detail,
            "input trace"
        );
        let mut ring = self.shared.input_trace.lock().expect("input_trace");
        while ring.len() >= INPUT_TRACE_CAP {
            ring.pop_front();
        }
        ring.push_back(entry);
    }

    /// Snapshot of the input-engine trace ring, oldest first.
    pub fn input_trace_snapshot(&self) -> Vec<InputTraceEntry> {
        self.shared
            .input_trace
            .lock()
            .expect("input_trace")
            .iter()
            .cloned()
            .collect()
    }

    /// `GET /api/input/trace` report.
    pub async fn input_trace_report(&self) -> InputTraceReport {
        let channel_open = self.input_channel_open().await;
        InputTraceReport {
            ok: true,
            seat: self.input_seat_str().to_string(),
            channel_open,
            capacity: INPUT_TRACE_CAP,
            entries: self.input_trace_snapshot(),
        }
    }

    /// Comprehensive status report for input sharing.
    pub async fn input_status_report(&self) -> InputStatusReport {
        let channel_open = self.input_channel_open().await;
        let active_peer = self
            .shared
            .input_peer
            .lock()
            .expect("input_peer")
            .as_ref()
            .map(|p| p.to_string());
        let has_real_sink = self.shared.input_real_sink.is_some();
        let (inject_degraded, inject_last_us, inject_max_us, inject_coalesced) = if has_real_sink {
            let (last_us, max_us) = crate::platform::input_inject_latency_us();
            (
                crate::platform::input_inject_degraded(),
                last_us,
                max_us,
                crate::platform::input_inject_coalesced(),
            )
        } else {
            (false, 0, 0, 0)
        };
        let rx_coalesced =
            self.shared.input_rx_moves_coalesced.load(Ordering::Relaxed) + inject_coalesced;
        let apply_last_us = self.shared.input_apply_last_us.load(Ordering::Relaxed);
        let apply_max_us = self.shared.input_apply_max_us.load(Ordering::Relaxed);
        let (rx_apply_last_us, rx_apply_max_us) = if cfg!(windows) && has_real_sink {
            (inject_last_us, inject_max_us.max(apply_max_us))
        } else {
            (apply_last_us, apply_max_us)
        };
        InputStatusReport {
            ok: true,
            channel_open,
            seat: self.input_seat_str().to_string(),
            active_peer,
            applied: self.shared.input_rx_applied.load(Ordering::SeqCst),
            dropped: self.shared.input_rx_dropped.load(Ordering::SeqCst),
            rx_buttons: self.shared.input_rx_buttons.load(Ordering::SeqCst),
            rx_wheel: self.shared.input_rx_wheel.load(Ordering::SeqCst),
            rx_keys: self.shared.input_rx_keys.load(Ordering::SeqCst),
            tx_buttons: self.shared.input_tx_buttons.load(Ordering::SeqCst),
            rx_moves_coalesced: rx_coalesced,
            rx_burst_max: self.shared.input_rx_burst_max.load(Ordering::Relaxed),
            rx_apply_last_us,
            rx_apply_max_us,
            tx_moves_coalesced: self.shared.input_tx_moves_coalesced.load(Ordering::Relaxed),
            capture_coalesced: self.shared.input_capture_coalesced.load(Ordering::Relaxed),
            inject_degraded,
            inject_last_us,
            inject_max_us,
            inject_coalesced,
        }
    }

    /// Start input sharing with channel auto-dial and strongly typed report return.
    pub async fn input_start_reported(
        &self,
        peer_target: Option<&str>,
    ) -> Result<InputControlReport, CoreError> {
        let target_id = match peer_target.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let id = self.resolve_peer(raw)?;
                let peers = self.live_peers();
                if !peers.iter().any(|p| p.device_id == id) {
                    return Err(CoreError::PeerNotFound(format!(
                        "peer {} is not connected",
                        id
                    )));
                }
                id
            }
            None => {
                if let Some(existing) = self.shared.input_peer.lock().expect("input_peer").clone() {
                    existing
                } else {
                    let mut peers = self.live_peers();
                    peers.sort_by_key(|p| p.device_id.to_string());
                    match peers.len() {
                        0 => return Err(CoreError::PeerNotFound("no connected peer".to_string())),
                        1 => peers[0].device_id.clone(),
                        _ => {
                            return Err(CoreError::Json(
                                "multiple peers connected; specify target peer".to_string(),
                            ))
                        }
                    }
                }
            }
        };

        let _ = self.ensure_input_capture();

        if !self.input_channel_open().await {
            self.open_input_settled(&target_id)
                .await
                .map_err(|e| CoreError::Json(format!("input open: {e}")))?;
        }

        let now = self.shared.clock.unix_ms();
        Ok(InputControlReport {
            ok: true,
            action: "start".to_string(),
            seat: self.input_seat_str().to_string(),
            channel_open: self.input_channel_open_sync(),
            peer: Some(target_id.to_string()),
            timestamp_ms: now,
        })
    }
}
