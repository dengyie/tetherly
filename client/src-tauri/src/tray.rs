// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Tray state derivation (ADR-139 §6.2, roadmap M3): the tray icon and
//! tooltip must show REAL daemon state, not a hardcoded "running" string.
//!
//! Three icon states (§6.1): this machine controls the seat (`local`),
//! a remote peer holds the input (`remote`), sharing paused (`paused`);
//! plus `offline` while the shell's SSE link is down. The derivation is a
//! pure function so unit tests pin it without a tray.
//!
//! Frame source: the shell's single SSE connection already forwards
//! `snapshot` / `input.changed` / `system.changed` frames; this module
//! folds only what it needs.

use serde::Deserialize;

/// Tray icon state, serialized lowercase for logging/tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    /// Seat is local: input stays on this machine.
    Local,
    /// Input is explicitly or automatically locked to the local screen.
    Locked,
    /// A remote peer holds the input (`seat == "remote"`).
    Remote,
    /// Sharing paused (input disabled via the pause switch).
    Paused,
    /// The daemon link is down (SSE offline).
    Offline,
}

impl TrayState {
    pub fn as_str(&self) -> &'static str {
        match self {
            TrayState::Local => "local",
            TrayState::Locked => "locked",
            TrayState::Remote => "remote",
            TrayState::Paused => "paused",
            TrayState::Offline => "offline",
        }
    }

    /// Human tooltip line; the peer alias resolves outside (device id here).
    pub fn tooltip(&self, peer: Option<&str>) -> String {
        match self {
            TrayState::Local => "Tetherly · 键鼠在本机".into(),
            TrayState::Locked => "Tetherly · 键鼠已锁定在本机".into(),
            TrayState::Remote => match peer {
                Some(p) => format!("Tetherly · 键鼠在 {p}"),
                None => "Tetherly · 键鼠被远端接管".into(),
            },
            TrayState::Paused => "Tetherly · 共享已暂停".into(),
            TrayState::Offline => "Tetherly · daemon 未连接".into(),
        }
    }
}

/// Human-readable tray status text for a structured [`crate::events::OfflineReason`].
pub fn offline_reason_status_line(reason: crate::events::OfflineReason) -> &'static str {
    match reason {
        crate::events::OfflineReason::Refused => "daemon 未运行",
        crate::events::OfflineReason::AuthFailed => "daemon 鉴权失败",
        crate::events::OfflineReason::TimedOut => "daemon 响应超时",
        crate::events::OfflineReason::Disconnected => "daemon 连接已断开",
    }
}

/// Human-readable tray tooltip for a structured [`crate::events::OfflineReason`].
pub fn offline_reason_tooltip(reason: crate::events::OfflineReason) -> &'static str {
    match reason {
        crate::events::OfflineReason::Refused => "Tetherly · daemon 未运行",
        crate::events::OfflineReason::AuthFailed => "Tetherly · daemon 鉴权失败",
        crate::events::OfflineReason::TimedOut => "Tetherly · daemon 响应超时",
        crate::events::OfflineReason::Disconnected => "Tetherly · daemon 连接已断开",
    }
}

/// Pure enablement and label state for native tray menu items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayMenuState {
    pub lock_enabled: bool,
    pub lock_label: &'static str,
    pub toggle_enabled: bool,
    pub toggle_label: &'static str,
    pub sync_clip_enabled: bool,
    pub reclaim_enabled: bool,
    pub reconnect_enabled: bool,
    pub restart_daemon_enabled: bool,
}

impl TrayMenuState {
    pub fn for_state(state: TrayState, reclaim_allowed: bool) -> Self {
        let online = state != TrayState::Offline;
        Self {
            lock_enabled: online,
            lock_label: match state {
                TrayState::Locked => "解除键鼠锁定",
                _ => "锁定键鼠在本机",
            },
            toggle_enabled: online,
            toggle_label: match state {
                TrayState::Paused => "恢复共享",
                _ => "暂停共享",
            },
            sync_clip_enabled: online,
            reclaim_enabled: online && reclaim_allowed,
            reconnect_enabled: true,
            restart_daemon_enabled: true,
        }
    }
}

/// The slices of the snapshot/events this module folds.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TrayFold {
    /// `input.seat` from `snapshot` / `input.changed`.
    seat: Option<String>,
    /// `settings.general.advertise` from `snapshot` / `settings.changed` —
    /// the real share switch (§6.2 "暂停"): off stops mdns advertisement so
    /// no peer can take over. NOTE `input.channel_open` is NOT the pause
    /// switch: it is false on an idle node (no control channel attached) and
    /// would render a fresh install permanently "paused".
    advertise: Option<bool>,
    /// `input.peer` (device id) while remote.
    peer: Option<String>,
    /// `input.role` (`controller` / `target` / `session_controller` / `session_target`).
    #[serde(default)]
    role: Option<String>,
    /// `input.cursor_here` (`true` on target while driven by controller).
    #[serde(default)]
    cursor_here: Option<bool>,
    /// `input.locked` (`true` when locked manually or by foreground fullscreen app).
    #[serde(default)]
    locked: Option<bool>,
    /// `input.lock_reason` (`"manual"` | `"fullscreen"`).
    #[serde(default)]
    lock_reason: Option<String>,
    /// `input.inject_degraded` (`true` when OS input hook/injector degraded).
    #[serde(default)]
    inject_degraded: bool,
    /// Device ID -> friendly name map folded from `snapshot` / `device.updated`.
    #[serde(skip)]
    device_names: std::collections::HashMap<String, String>,
    /// Device ID -> online+trusted status for online peer count.
    #[serde(skip)]
    device_online: std::collections::HashMap<String, bool>,
}

impl TrayFold {
    fn default_true() -> bool {
        true
    }

    pub fn online_peers(&self) -> usize {
        self.device_online.values().filter(|&&on| on).count()
    }

    /// Fold one envelope frame's bare payload; unknown event types are
    /// ignored (the tray does not need every topic). Returns `true` when the
    /// frame belonged to a tray-tracked topic and was successfully folded.
    pub fn apply(&mut self, ty: &str, data: &serde_json::Value) -> bool {
        match ty {
            "snapshot" => {
                if let Ok(v) = <SnapshotSlice as Deserialize>::deserialize(data) {
                    self.seat = Some(v.input.seat);
                    if let Some(g) = v.general {
                        self.advertise = Some(g.advertise);
                    }
                    self.peer = v.input.peer;
                    self.role = v.input.role;
                    self.cursor_here = v.input.cursor_here;
                    self.locked = v.input.locked;
                    self.lock_reason = v.input.lock_reason;
                    self.inject_degraded = v.input.inject_degraded.unwrap_or(false);
                    self.device_online.clear();
                    self.device_names.clear();
                    for d in v.devices {
                        self.device_online
                            .insert(d.id.clone(), d.online && d.trusted && !d.blocked);
                        let label = preferred_device_name(&d.id, &d.name, d.alias.as_deref());
                        self.device_names.insert(d.id, label);
                    }
                    return true;
                }
                false
            }
            "input.changed" => {
                if let Ok(v) = <InputSlice as Deserialize>::deserialize(data) {
                    self.seat = Some(v.seat);
                    self.peer = v.peer;
                    self.role = v.role;
                    self.cursor_here = v.cursor_here;
                    self.locked = v.locked;
                    self.lock_reason = v.lock_reason;
                    self.inject_degraded = v.inject_degraded.unwrap_or(false);
                    return true;
                }
                false
            }
            "device.updated" => {
                // Wire `Event::DeviceUpdated` sends `{"device": Device}` while
                // simplified test fixtures may pass `{id, name}` flat.
                let src = data.get("device").unwrap_or(data);
                if let Ok(d) = <tetherly_api::Device as Deserialize>::deserialize(src) {
                    self.device_online
                        .insert(d.id.clone(), d.online && d.trusted && !d.blocked);
                    let label = preferred_device_name(&d.id, &d.name, d.alias.as_deref());
                    self.device_names.insert(d.id, label);
                    return true;
                } else if let Ok(d) = <DeviceSlice as Deserialize>::deserialize(src) {
                    self.device_online
                        .insert(d.id.clone(), d.online && d.trusted && !d.blocked);
                    let label = preferred_device_name(&d.id, &d.name, d.alias.as_deref());
                    self.device_names.insert(d.id, label);
                    return true;
                }
                false
            }
            "device.removed" => {
                if let Some(id) = data.get("id").and_then(|v| v.as_str()) {
                    self.device_names.remove(id);
                    self.device_online.remove(id);
                    return true;
                }
                false
            }
            "settings.changed" => {
                if let Ok(v) = <SettingsSlice as Deserialize>::deserialize(data) {
                    self.advertise = Some(v.general.advertise);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Current tray state; offline overrides everything (the fold goes
    /// stale the moment the link drops). Remote outranks paused: someone
    /// else holds the wheel regardless of advertisement.
    pub fn state(&self, link_up: bool) -> TrayState {
        if !link_up {
            return TrayState::Offline;
        }
        if self.seat.as_deref() == Some("remote") {
            return TrayState::Remote;
        }
        if self.advertise == Some(false) {
            return TrayState::Paused;
        }
        if self.locked == Some(true) {
            return TrayState::Locked;
        }
        TrayState::Local
    }

    pub fn peer(&self) -> Option<&str> {
        self.peer.as_deref()
    }

    /// Friendly peer name if known in the folded device map, else raw peer ID.
    pub fn peer_display(&self) -> Option<&str> {
        let id = self.peer.as_deref()?;
        Some(self.device_names.get(id).map(String::as_str).unwrap_or(id))
    }

    pub fn is_target_driven(&self) -> bool {
        self.cursor_here == Some(true)
            && matches!(self.role.as_deref(), Some("target" | "session_target"))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn inject_degraded(&self) -> bool {
        self.inject_degraded
    }

    /// Role-aware menu status line (distinguishes controller roaming to peer
    /// vs target desktop currently driven by peer).
    pub fn status_line(&self, link_up: bool) -> String {
        let state = self.state(link_up);
        let peer_name = self.peer_display();
        let mut line = match (state, peer_name) {
            (TrayState::Local, _) => "键鼠在本机".to_string(),
            (TrayState::Locked, _) if self.lock_reason.as_deref() == Some("fullscreen") => {
                "全屏自动锁定在本机".to_string()
            }
            (TrayState::Locked, _) => "键鼠已锁定在本机".to_string(),
            (TrayState::Remote, Some(p)) if self.is_target_driven() => format!("由 {p} 控制本机"),
            (TrayState::Remote, Some(p)) => format!("键鼠在 {p}"),
            (TrayState::Remote, None) => "键鼠被远端接管".to_string(),
            (TrayState::Paused, _) => "共享已暂停".to_string(),
            (TrayState::Offline, _) => "daemon 未连接".to_string(),
        };
        if self.inject_degraded && state != TrayState::Offline {
            line.push_str(" · 输入钩子降级");
        }
        line
    }

    /// Role-aware tray hover tooltip.
    pub fn tooltip_line(&self, link_up: bool) -> String {
        let state = self.state(link_up);
        let mut line =
            if state == TrayState::Locked && self.lock_reason.as_deref() == Some("fullscreen") {
                "Tetherly · 全屏应用自动锁定在本机".into()
            } else if state == TrayState::Remote && self.is_target_driven() {
                if let Some(p) = self.peer_display() {
                    format!("Tetherly · 由 {p} 控制本机")
                } else {
                    state.tooltip(self.peer_display())
                }
            } else if state == TrayState::Local && self.online_peers() > 0 {
                format!(
                    "Tetherly · 键鼠在本机（{} 台设备在线）",
                    self.online_peers()
                )
            } else {
                state.tooltip(self.peer_display())
            };
        if self.inject_degraded && state != TrayState::Offline {
            line.push_str(" · 输入钩子降级");
        }
        line
    }
}

#[derive(Deserialize)]
struct SnapshotSlice {
    input: InputSlice,
    #[serde(default)]
    devices: Vec<DeviceSlice>,
    /// The v1 `Snapshot` is `{system, devices, pairing, input}` — it carries
    /// no settings section, so this is absent on the real wire and only
    /// present on richer mock payloads. Requiring it made the whole snapshot
    /// fail to deserialize and left the tray fold empty until the first
    /// `input.changed`.
    #[serde(default)]
    general: Option<GeneralSlice>,
}

fn preferred_device_name(id: &str, name: &str, alias: Option<&str>) -> String {
    alias
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != id)
        .unwrap_or(name)
        .to_string()
}

#[derive(Deserialize)]
struct DeviceSlice {
    id: String,
    name: String,
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    online: bool,
    #[serde(default = "TrayFold::default_true")]
    trusted: bool,
    #[serde(default)]
    blocked: bool,
}

#[derive(Deserialize)]
struct GeneralSlice {
    advertise: bool,
}

#[derive(Deserialize)]
struct SettingsSlice {
    general: GeneralSlice,
}

#[derive(Deserialize)]
struct InputSlice {
    seat: String,
    peer: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    cursor_here: Option<bool>,
    #[serde(default)]
    locked: Option<bool>,
    #[serde(default)]
    lock_reason: Option<String>,
    #[serde(default)]
    inject_degraded: Option<bool>,
}

/// The status-tint colors per tray state, as (r, g, b): green = all good on
/// this machine, blue = locked to local screen, amber = a peer holds the wheel,
/// gray = paused, red = the daemon link is down.
pub fn tint(state: TrayState) -> (u8, u8, u8) {
    match state {
        TrayState::Local => (94, 214, 178),
        TrayState::Locked => (59, 130, 246),
        TrayState::Remote => (255, 176, 59),
        TrayState::Paused => (120, 130, 145),
        TrayState::Offline => (170, 60, 60),
    }
}

/// The 32×32 embedded tray glyph: the mango brand mark
/// (`assets/brand/tray-32.rgba`, straight-alpha RGBA, top-down), copied
/// into a `const` so no asset file is loaded at runtime.
/// [`TrayState::tinted_icon`] paints the state badge over its corner.
pub const GLYPH: [u8; 32 * 32 * 4] = *include_bytes!("../../../assets/brand/tray-32.rgba");

/// State badge geometry: centre and radius (pixels) of the dot painted by
/// [`TrayState::tinted_icon`]. A 1px dark ring keeps it legible on both light
/// and dark menu bars.
pub const BADGE_CENTER: (f32, f32) = (24.5, 24.5);
pub const BADGE_RADIUS: f32 = 6.0;
const BADGE_RING: (u8, u8, u8) = (16, 42, 60);

impl TrayState {
    /// Paint this state's [`tint`] badge over the bottom-right corner of
    /// `base`; every pixel outside the badge is left as the brand mark.
    ///
    /// Pure so tests can pin the badge behavior without a tray.
    pub fn tinted_icon(&self, base: &[u8]) -> tauri::image::Image<'static> {
        let mut rgba = base.to_vec();
        let (r, g, b) = tint(*self);
        let (cx, cy) = BADGE_CENTER;
        let dot2 = BADGE_RADIUS * BADGE_RADIUS;
        let ring2 = (BADGE_RADIUS + 1.0) * (BADGE_RADIUS + 1.0);
        for y in 0..32usize {
            for x in 0..32usize {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let d2 = dx * dx + dy * dy;
                let i = (y * 32 + x) * 4;
                if d2 <= dot2 {
                    rgba[i..i + 4].copy_from_slice(&[r, g, b, 255]);
                } else if d2 <= ring2 {
                    rgba[i..i + 4].copy_from_slice(&[
                        BADGE_RING.0,
                        BADGE_RING.1,
                        BADGE_RING.2,
                        255,
                    ]);
                }
            }
        }
        tauri::image::Image::new_owned(rgba, 32, 32)
    }
}

/// One desktop notification worth surfacing, derived from a folded frame.
/// The derivation is pure so tests pin WHEN the shell buzzes the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
}

/// Bounded capacity for [`NoticeSeen`] so long-running sessions never grow
/// unboundedly.
pub const MAX_NOTICE_SEEN: usize = 1024;

/// Identity-based notification dedup for `activity.changed` (§177).
///
/// The daemon publishes the FULL Activity resource on every Activity-topic
/// change (message sent/received, handoff dispatched, candidate expiry …),
/// so a plain "unread > 0" test re-buzzes the SAME unread message on every
/// unrelated frame for as long as the user leaves it unread. The gate
/// remembers which item identities have already been surfaced; only a
/// never-seen-before unread message / un-opened handoff notifies again.
/// Reconnecting resets nothing deliberately: identities are stable.
#[derive(Debug, Default)]
pub struct NoticeSeen {
    seen: std::collections::HashSet<String>,
    order: std::collections::VecDeque<String>,
}

impl NoticeSeen {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: String) -> bool {
        if !self.seen.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > MAX_NOTICE_SEEN {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
        true
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// Whether the daemon's notification config (`GET /api/v1/notify/config`)
/// allows desktop notifications. Anything unreadable counts as OFF (§234:
/// notifications are opt-in on every platform).
pub fn notices_enabled(config: &serde_json::Value) -> bool {
    if let Ok(cfg) = <tetherly_api::NotifyConfigDto as Deserialize>::deserialize(config) {
        return cfg.banners_enabled;
    }
    config["config"]["banners_enabled"]
        .as_bool()
        .or_else(|| config["banners_enabled"].as_bool())
        .unwrap_or(false)
}

/// Decide whether a forwarded frame deserves a system notification.
/// Rules (§6.2 acceptance: 系统通知):
/// - seat → remote: a peer took over the keyboard/mouse NOW;
/// - seat → local after remote: the wheel came back;
/// - `activity.changed`: new unread inbound messages / handoffs — gated by
///   [`NoticeSeen`] so a full-section republication never re-buzzes items
///   the user already had surfaced (§177).
pub fn notice_for(
    seat_was_remote: bool,
    ty: &str,
    data: &serde_json::Value,
    seen: &mut NoticeSeen,
) -> Option<Notice> {
    match ty {
        "input.changed" => {
            let seat = data.get("seat").and_then(|v| v.as_str())?;
            match (seat_was_remote, seat) {
                (false, "remote") => Some(Notice {
                    title: "Tetherly".into(),
                    body: "键鼠已被远端接管".into(),
                }),
                (true, "local") => Some(Notice {
                    title: "Tetherly".into(),
                    body: "键鼠已回到本机".into(),
                }),
                _ => None,
            }
        }
        "activity.changed" => {
            // Collect identities of items worth surfacing THIS frame. Ids
            // may be absent in degenerate payloads: fall back to content
            // identity (`text`/`url`) so malformed entries still dedup by value.
            let id_of = |x: &serde_json::Value, prefix: &str, field: &str| -> String {
                match x["id"].as_str() {
                    Some(id) if !id.is_empty() => format!("{prefix}:{id}"),
                    _ => format!("{prefix}:~{}", x[field]),
                }
            };
            let mut fresh_msgs: Vec<&serde_json::Value> = Vec::new();
            for m in data["messages"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                if m["read"] == false {
                    let key = id_of(m, "msg", "text");
                    if seen.insert(key) {
                        fresh_msgs.push(m);
                    }
                }
            }
            let mut fresh_handoffs: Vec<&serde_json::Value> = Vec::new();
            for h in data["handoffs"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                if h["status"].as_str() == Some("pending") && h["opened_ms"].is_null() {
                    let key = id_of(h, "hand", "url");
                    if seen.insert(key) {
                        fresh_handoffs.push(h);
                    }
                }
            }
            if fresh_msgs.is_empty() && fresh_handoffs.is_empty() {
                return None;
            }
            let mut parts = Vec::new();
            if !fresh_msgs.is_empty() {
                parts.push(format!("{} 条新消息", fresh_msgs.len()));
            }
            if !fresh_handoffs.is_empty() {
                parts.push(format!("{} 个待打开的接续", fresh_handoffs.len()));
            }
            Some(Notice {
                title: "Tetherly".into(),
                body: parts.join("，"),
            })
        }
        _ => None,
    }
}

/// Build an OS notification banner when genuinely new pending incoming file
/// offers arrive (`GET /api/v1/offers`), deduplicated across republishes by
/// [`NoticeSeen`].
pub fn offer_notice_for(data: &serde_json::Value, seen: &mut NoticeSeen) -> Option<Notice> {
    let offers = data["offers"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut fresh: Vec<&serde_json::Value> = Vec::new();
    for o in offers {
        if o["expired"].as_bool() == Some(true) {
            continue;
        }
        let key = match o["transfer_id"].as_str() {
            Some(id) if !id.is_empty() => format!("offer:{id}"),
            _ => format!("offer:~{}:{}", o["peer"], o["filename"]),
        };
        if seen.insert(key) {
            fresh.push(o);
        }
    }
    if fresh.is_empty() {
        return None;
    }
    let body = if fresh.len() == 1 {
        let o = fresh[0];
        let from = o["peer_alias"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| o["peer"].as_str().map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or("对端设备");
        let name = o["filename"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("文件");
        format!("{from} 请求发送：{name}")
    } else {
        format!("{} 个待接收文件请求", fresh.len())
    };
    Some(Notice {
        title: "Tetherly".into(),
        body,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn notices_follow_the_daemon_banner_switch_and_default_off() {
        use super::notices_enabled;
        let on = serde_json::json!({"config": {"banners_enabled": true}});
        let off = serde_json::json!({"config": {"banners_enabled": false}});
        assert!(notices_enabled(&on));
        assert!(!notices_enabled(&off));
        // Unknown / unreadable config never buzzes the user.
        assert!(!notices_enabled(&serde_json::json!({})));
        assert!(!notices_enabled(&serde_json::Value::Null));
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn offline_overrides_stale_fold() {
        let mut f = TrayFold::default();
        f.apply("input.changed", &json!({"seat": "remote", "peer": "d1"}));
        assert_eq!(f.state(false), TrayState::Offline);
        assert_eq!(f.state(true), TrayState::Remote);
    }

    #[test]
    fn snapshot_and_input_changed_fold_alike() {
        let snap = json!({
            "system": {"name": "mac"},
            "input": {"seat": "local", "channel_open": false, "peer": null},
            "general": {"advertise": true}
        });
        let mut f = TrayFold::default();
        f.apply("snapshot", &snap);
        assert_eq!(f.state(true), TrayState::Local);
        f.apply("input.changed", &json!({"seat": "remote", "peer": "d1"}));
        assert_eq!(f.state(true), TrayState::Remote);
        assert_eq!(f.peer(), Some("d1"));
    }

    #[test]
    fn real_snapshot_without_general_still_folds_the_seat() {
        // Live v1 snapshot shape: no `general` section at all.
        let mut f = TrayFold::default();
        f.apply(
            "snapshot",
            &json!({
                "system": {"name": "mac"},
                "devices": [],
                "pairing": {"mode": "idle"},
                "input": {"seat": "remote", "channel_open": true, "peer": "d9"}
            }),
        );
        assert_eq!(f.state(true), TrayState::Remote);
        assert_eq!(f.peer(), Some("d9"));
    }

    #[test]
    fn snapshot_ignores_blocked_devices_and_prunes_stale_names() {
        let mut f = TrayFold::default();
        f.apply(
            "snapshot",
            &json!({
                "devices": [
                    {"id": "d1", "name": "Old", "online": true, "trusted": true, "blocked": false},
                    {"id": "d2", "name": "Blocked", "online": true, "trusted": true, "blocked": true}
                ],
                "input": {"seat": "local", "peer": null}
            }),
        );
        assert_eq!(f.online_peers(), 1);
        f.apply(
            "snapshot",
            &json!({
                "devices": [],
                "input": {"seat": "remote", "peer": "d1"}
            }),
        );
        // Stale name for removed device must be cleared on fresh snapshot.
        assert_eq!(f.peer_display(), Some("d1"));
    }

    #[test]
    fn settings_changed_flips_pause_state() {
        let mut f = TrayFold::default();
        f.apply(
            "snapshot",
            &json!({
                "input": {"seat": "local", "channel_open": false, "peer": null},
                "general": {"advertise": true}
            }),
        );
        assert_eq!(f.state(true), TrayState::Local);
        f.apply(
            "settings.changed",
            &json!({"general": {"advertise": false, "name": "Desk"}}),
        );
        assert_eq!(f.state(true), TrayState::Paused);
        f.apply(
            "settings.changed",
            &json!({"general": {"advertise": true, "name": "Desk"}}),
        );
        assert_eq!(f.state(true), TrayState::Local);
    }

    #[test]
    fn idle_channel_open_is_not_paused() {
        // Regression: a fresh idle node reports channel_open=false; that is
        // the no-channel-attached normal, not the pause switch.
        let mut f = TrayFold::default();
        f.apply(
            "snapshot",
            &json!({
                "input": {"seat": "local", "channel_open": false, "peer": null},
                "general": {"advertise": true}
            }),
        );
        assert_eq!(f.state(true), TrayState::Local);
    }

    #[test]
    fn remote_outranks_paused() {
        let mut f = TrayFold::default();
        f.apply(
            "snapshot",
            &json!({
                "input": {"seat": "remote", "channel_open": true, "peer": "d2"},
                "general": {"advertise": false}
            }),
        );
        assert_eq!(f.state(true), TrayState::Remote, "someone has the wheel");
    }

    #[test]
    fn unknown_events_and_malformed_payloads_are_ignored() {
        let mut f = TrayFold::default();
        f.apply("activity.changed", &json!({"activity": {}}));
        f.apply("input.changed", &json!({"seat": 42}));
        assert_eq!(f.state(true), TrayState::Local, "no valid fold yet");
    }

    #[test]
    fn tooltips_cover_all_states_with_peer_name() {
        assert_eq!(TrayState::Local.tooltip(None), "Tetherly · 键鼠在本机");
        assert_eq!(
            TrayState::Remote.tooltip(Some("Windows")),
            "Tetherly · 键鼠在 Windows"
        );
        assert_eq!(TrayState::Remote.tooltip(None), "Tetherly · 键鼠被远端接管");
        assert_eq!(TrayState::Paused.tooltip(None), "Tetherly · 共享已暂停");
        assert_eq!(TrayState::Offline.tooltip(None), "Tetherly · daemon 未连接");
    }

    #[test]
    fn target_driven_fold_distinguishes_controller_and_resolves_device_name() {
        let mut f = TrayFold::default();
        f.apply(
            "snapshot",
            &json!({
                "devices": [{"id": "tdev_desk", "name": "home-win"}],
                "input": {
                    "seat": "remote",
                    "peer": "tdev_desk",
                    "role": "target",
                    "cursor_here": true
                }
            }),
        );
        assert_eq!(f.status_line(true), "由 home-win 控制本机");
        assert_eq!(f.tooltip_line(true), "Tetherly · 由 home-win 控制本机");

        f.apply(
            "input.changed",
            &json!({
                "seat": "remote",
                "peer": "tdev_desk",
                "role": "controller",
                "cursor_here": false
            }),
        );
        assert_eq!(f.status_line(true), "键鼠在 home-win");
        assert_eq!(f.tooltip_line(true), "Tetherly · 键鼠在 home-win");
    }

    #[test]
    fn state_names_are_stable() {
        assert_eq!(TrayState::Local.as_str(), "local");
        assert_eq!(TrayState::Locked.as_str(), "locked");
        assert_eq!(TrayState::Remote.as_str(), "remote");
        assert_eq!(TrayState::Paused.as_str(), "paused");
        assert_eq!(TrayState::Offline.as_str(), "offline");
    }

    #[test]
    fn locked_fold_and_menu_state() {
        let mut f = TrayFold::default();
        f.apply(
            "input.changed",
            &json!({
                "seat": "local",
                "locked": true,
                "lock_reason": "manual"
            }),
        );
        assert_eq!(f.state(true), TrayState::Locked);
        assert_eq!(f.status_line(true), "键鼠已锁定在本机");
        let menu = TrayMenuState::for_state(TrayState::Locked, false);
        assert!(menu.lock_enabled);
        assert_eq!(menu.lock_label, "解除键鼠锁定");

        f.apply(
            "input.changed",
            &json!({
                "seat": "local",
                "locked": true,
                "lock_reason": "fullscreen"
            }),
        );
        assert_eq!(f.status_line(true), "全屏自动锁定在本机");
        assert_eq!(f.tooltip_line(true), "Tetherly · 全屏应用自动锁定在本机");
    }

    #[test]
    fn glyph_is_32x32_rgba_brand_mark() {
        assert_eq!(GLYPH.len(), 32 * 32 * 4);
        // Outside the mark the icon is transparent …
        assert_eq!(GLYPH[3], 0);
        // … and the mark itself is opaque where the brand asset draws.
        let i = (8 * 32 + 10) * 4;
        assert!(GLYPH[i + 3] > 240, "brand pixel is visible");
    }

    #[test]
    fn tint_colors_are_distinct_per_state() {
        let ts = [
            tint(TrayState::Local),
            tint(TrayState::Locked),
            tint(TrayState::Remote),
            tint(TrayState::Paused),
            tint(TrayState::Offline),
        ];
        for (a, b) in ts.iter().zip(ts.iter().skip(1)) {
            assert_ne!(a, b, "every state needs a distinguishable tint");
        }
    }

    #[test]
    fn tinted_icon_paints_state_badge_and_keeps_mark() {
        let icon = TrayState::Remote.tinted_icon(&GLYPH);
        let rgba = icon.rgba();
        // Badge centre carries the state tint, fully opaque.
        let i = (24 * 32 + 24) * 4;
        let (r, g, b) = tint(TrayState::Remote);
        assert_eq!(
            (rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]),
            (r, g, b, 255)
        );
        // The ring just outside the dot is dark so the badge reads on any bar.
        let k = (24 * 32 + 31) * 4;
        assert_eq!((rgba[k], rgba[k + 1], rgba[k + 2]), BADGE_RING);
        // A pixel far from the badge is the untouched brand mark.
        let j = (5 * 32 + 10) * 4;
        assert_eq!(&rgba[j..j + 4], &GLYPH[j..j + 4]);
    }

    #[test]
    fn takeover_and_return_seat_changes_notify() {
        let mut seen = NoticeSeen::new();
        let n = notice_for(
            false,
            "input.changed",
            &json!({"seat": "remote", "peer": "d1"}),
            &mut seen,
        )
        .expect("takeover must notify");
        assert_eq!(n.body, "键鼠已被远端接管");
        let n = notice_for(
            true,
            "input.changed",
            &json!({"seat": "local", "peer": null}),
            &mut seen,
        )
        .expect("return must notify");
        assert_eq!(n.body, "键鼠已回到本机");
    }

    #[test]
    fn local_seat_transitions_do_not_notify() {
        let mut seen = NoticeSeen::new();
        assert!(notice_for(
            false,
            "input.changed",
            &json!({"seat": "local", "peer": null}),
            &mut seen
        )
        .is_none());
        assert!(notice_for(
            true,
            "input.changed",
            &json!({"seat": "remote", "peer": "d"}),
            &mut seen
        )
        .is_none());
    }

    #[test]
    fn unread_activity_notifies_only_when_new() {
        let data = json!({
            "messages": [
                {"id": "m1", "read": false, "text": "hi"},
                {"id": "m2", "read": true, "text": "old"}
            ],
            "handoffs": [{"id": "h1", "status": "pending", "opened_ms": null, "url": "https://x"}]
        });
        let mut seen = NoticeSeen::new();
        let n = notice_for(false, "activity.changed", &data, &mut seen).expect("unread exists");
        assert_eq!(n.body, "1 条新消息，1 个待打开的接续");
        // Everything read/opened: silent.
        let quiet = json!({
            "messages": [{"id": "m1", "read": true}],
            "handoffs": [{"id": "h1", "status": "opened", "opened_ms": 123}]
        });
        assert!(notice_for(false, "activity.changed", &quiet, &mut seen).is_none());
        // Unrelated events never notify.
        assert!(notice_for(false, "transfers.changed", &data, &mut seen).is_none());
    }

    /// §177: the daemon republishes the FULL Activity resource on every
    /// Activity-topic change. Without identity dedup, an unread message the
    /// user leaves alone re-buzzed on each unrelated frame (per-frame count
    /// was stateless). The seen-set must collapse the republish to silence
    /// and surface only genuinely NEW identities.
    #[test]
    fn activity_republish_does_not_rebuzz_known_items() {
        let frame = |extra: serde_json::Value| {
            json!({
                "messages": [
                    {"id": "m1", "read": false, "text": "hi"},
                    extra
                ],
                "handoffs": [{"id": "h1", "status": "pending", "opened_ms": null, "url": "https://x"}]
            })
        };
        let mut seen = NoticeSeen::new();
        // First frame: both items surface.
        let n = notice_for(
            false,
            "activity.changed",
            &frame(json!({"id": "mX", "read": true})),
            &mut seen,
        )
        .expect("first frame notifies");
        assert_eq!(n.body, "1 条新消息，1 个待打开的接续");
        // Same identities republished on an unrelated topic change (e.g. a
        // message SENT elsewhere): silent.
        assert!(
            notice_for(
                false,
                "activity.changed",
                &frame(json!({"id": "mX", "read": true})),
                &mut seen
            )
            .is_none(),
            "republished identical unread identities must not re-buzz"
        );
        // A genuinely NEW unread message notifies — with only the new count.
        let n = notice_for(
            false,
            "activity.changed",
            &frame(json!({"id": "m2", "read": false})),
            &mut seen,
        )
        .expect("new message notifies");
        assert_eq!(n.body, "1 条新消息");
        // And it too stays silent from then on.
        assert!(notice_for(
            false,
            "activity.changed",
            &frame(json!({"id": "m2", "read": false})),
            &mut seen
        )
        .is_none());
        // A handoff opened then a NEW one arriving: only the new one counts.
        let open1 = json!({
            "messages": [{"id": "m1", "read": false}],
            "handoffs": [{"id": "h1", "opened_ms": 999, "url": "u"}]
        });
        assert!(notice_for(false, "activity.changed", &open1, &mut seen).is_none());
        let new_hand = json!({
            "messages": [{"id": "m1", "read": false}],
            "handoffs": [
                {"id": "h1", "status": "opened", "opened_ms": 999, "url": "u"},
                {"id": "h2", "status": "pending", "opened_ms": null, "url": "u2"}
            ]
        });
        let n = notice_for(false, "activity.changed", &new_hand, &mut seen)
            .expect("new handoff notifies");
        assert_eq!(n.body, "1 个待打开的接续");
    }

    #[test]
    fn activity_dismissed_and_rejected_handoffs_do_not_notify() {
        let mut seen = NoticeSeen::new();
        let data = json!({
            "messages": [],
            "handoffs": [
                {"id": "h-dis", "status": "dismissed", "opened_ms": null, "url": "https://a"},
                {"id": "h-rej", "status": "rejected", "opened_ms": null, "url": "https://b"}
            ]
        });
        assert!(notice_for(false, "activity.changed", &data, &mut seen).is_none());

        let with_pending = json!({
            "messages": [],
            "handoffs": [
                {"id": "h-dis", "status": "dismissed", "opened_ms": null, "url": "https://a"},
                {"id": "h-rej", "status": "rejected", "opened_ms": null, "url": "https://b"},
                {"id": "h-pend", "status": "pending", "opened_ms": null, "url": "https://c"}
            ]
        });
        let n = notice_for(false, "activity.changed", &with_pending, &mut seen)
            .expect("pending handoff notifies once");
        assert_eq!(n.body, "1 个待打开的接续");
        assert!(notice_for(false, "activity.changed", &with_pending, &mut seen).is_none());
    }

    #[test]
    fn activity_id_fallback_distinguishes_distinct_texts_and_urls() {
        let mut seen = NoticeSeen::new();
        let frame = json!({
            "messages": [
                {"read": false, "text": "hello"},
                {"read": false, "text": "world"}
            ],
            "handoffs": [
                {"status": "pending", "opened_ms": null, "url": "https://one.example"},
                {"status": "pending", "opened_ms": null, "url": "https://two.example"}
            ]
        });
        let n = notice_for(false, "activity.changed", &frame, &mut seen).expect("both items count");
        assert_eq!(n.body, "2 条新消息，2 个待打开的接续");
        assert!(notice_for(false, "activity.changed", &frame, &mut seen).is_none());
    }

    #[test]
    fn offer_notice_deduplicates_pending_offers() {
        let mut seen = NoticeSeen::new();
        let single = json!({
            "offers": [
                {"transfer_id": "tx-1", "filename": "photo.png", "peer": "p1", "peer_alias": "Pixel 9"}
            ]
        });
        let n1 = offer_notice_for(&single, &mut seen).expect("single offer notifies");
        assert_eq!(n1.body, "Pixel 9 请求发送：photo.png");
        assert!(offer_notice_for(&single, &mut seen).is_none());

        let more = json!({
            "offers": [
                {"transfer_id": "tx-1", "filename": "photo.png", "peer": "p1", "peer_alias": "Pixel 9"},
                {"transfer_id": "tx-2", "filename": "a.zip", "peer": "p1"},
                {"transfer_id": "tx-3", "filename": "b.zip", "peer": "p2"}
            ]
        });
        let n2 = offer_notice_for(&more, &mut seen).expect("two new offers notify");
        assert_eq!(n2.body, "2 个待接收文件请求");
    }

    #[test]
    fn notice_seen_evicts_oldest_above_capacity() {
        let mut seen = NoticeSeen::new();
        for i in 0..(MAX_NOTICE_SEEN + 10) {
            assert!(seen.insert(format!("msg:m{i}")));
        }
        assert_eq!(seen.len(), MAX_NOTICE_SEEN);
        // Oldest keys were evicted, newest remain deduplicated.
        assert!(!seen.insert(format!("msg:m{}", MAX_NOTICE_SEEN + 9)));
        assert!(seen.insert("msg:m0".to_string()));
        assert_eq!(seen.len(), MAX_NOTICE_SEEN);
    }

    #[test]
    fn device_names_prefer_non_empty_alias_and_reclaim_gates_target_driven() {
        let mut f = TrayFold::default();
        f.apply(
            "snapshot",
            &json!({
                "devices": [
                    {"id": "d1", "name": "DESKTOP-123", "alias": "Studio Mac", "online": true, "trusted": true},
                    {"id": "d2", "name": "Laptop-X", "alias": "   ", "online": true, "trusted": true}
                ],
                "input": {
                    "seat": "remote",
                    "peer": "d1",
                    "role": "target",
                    "cursor_here": true
                }
            }),
        );
        assert_eq!(f.peer_display(), Some("Studio Mac"));
        assert!(f.is_target_driven());
        assert_eq!(f.state(true), TrayState::Remote);
        // Target-driven must NOT allow reclaim; controller roaming DOES allow reclaim.
        let reclaim_allowed = |fold: &TrayFold, link_up: bool| {
            fold.state(link_up) == TrayState::Remote && !fold.is_target_driven()
        };
        assert!(!reclaim_allowed(&f, true));

        f.apply(
            "device.updated",
            &json!({"id": "d1", "name": "DESKTOP-123", "alias": "Workstation", "online": true, "trusted": true}),
        );
        f.apply(
            "input.changed",
            &json!({"seat": "remote", "peer": "d1", "role": "controller", "cursor_here": false}),
        );
        assert_eq!(f.peer_display(), Some("Workstation"));
        assert!(!f.is_target_driven());
        assert!(reclaim_allowed(&f, true));

        f.apply(
            "input.changed",
            &json!({"seat": "remote", "peer": "d2", "role": "controller", "cursor_here": false}),
        );
        assert_eq!(f.peer_display(), Some("Laptop-X"));
    }

    #[test]
    fn device_updated_slice_fallback_respects_blocked() {
        let mut f = TrayFold::default();
        f.apply(
            "device.updated",
            &json!({"id": "d1", "name": "Peer1", "online": true, "trusted": true, "blocked": false}),
        );
        f.apply(
            "device.updated",
            &json!({"id": "d2", "name": "BlockedPeer", "online": true, "trusted": true, "blocked": true}),
        );
        assert_eq!(f.online_peers(), 1);
    }

    #[test]
    fn preferred_device_name_ignores_placeholder_device_id_alias() {
        assert_eq!(
            preferred_device_name("tdev_abc", "DESKTOP-QAU15K5", Some("tdev_abc")),
            "DESKTOP-QAU15K5"
        );
        assert_eq!(
            preferred_device_name("tdev_abc", "DESKTOP-QAU15K5", Some("联通云Win")),
            "联通云Win"
        );
    }

    #[test]
    fn cold_start_offline_disables_toggle_and_enables_recovery() {
        let offline = TrayMenuState::for_state(TrayState::Offline, true);
        assert!(
            !offline.toggle_enabled,
            "toggle must stay disabled while offline"
        );
        assert!(!offline.sync_clip_enabled);
        assert!(!offline.reclaim_enabled);
        assert!(offline.reconnect_enabled);
        assert!(offline.restart_daemon_enabled);

        let paused = TrayMenuState::for_state(TrayState::Paused, false);
        assert!(paused.toggle_enabled);
        assert_eq!(paused.toggle_label, "恢复共享");
        assert!(paused.sync_clip_enabled);

        let local = TrayMenuState::for_state(TrayState::Local, false);
        assert!(local.toggle_enabled);
        assert_eq!(local.toggle_label, "暂停共享");
    }

    #[test]
    fn inject_degraded_surfaces_hint_while_online_and_resets_on_recovery() {
        let mut f = TrayFold::default();
        assert!(!f.inject_degraded());

        f.apply(
            "snapshot",
            &json!({
                "devices": [{"id": "d1", "name": "Mac", "online": true, "trusted": true}],
                "input": {"seat": "local", "peer": null, "inject_degraded": true}
            }),
        );
        assert!(f.inject_degraded());
        assert_eq!(
            f.tooltip_line(true),
            "Tetherly · 键鼠在本机（1 台设备在线） · 输入钩子降级"
        );
        assert_eq!(f.status_line(true), "键鼠在本机 · 输入钩子降级");

        // Offline masks the hint because the daemon link is down.
        assert_eq!(f.state(false), TrayState::Offline);
        assert_eq!(f.tooltip_line(false), "Tetherly · daemon 未连接");
        assert_eq!(f.status_line(false), "daemon 未连接");

        // Explicit recovery via `inject_degraded: false` clears the hint.
        f.apply(
            "input.changed",
            &json!({"seat": "local", "peer": null, "inject_degraded": false}),
        );
        assert!(!f.inject_degraded());
        assert_eq!(
            f.tooltip_line(true),
            "Tetherly · 键鼠在本机（1 台设备在线）"
        );
        assert_eq!(f.status_line(true), "键鼠在本机");

        // Re-degrade, then recover via `input.changed` omitting `inject_degraded`.
        f.apply(
            "input.changed",
            &json!({"seat": "remote", "peer": "d1", "inject_degraded": true}),
        );
        assert!(f.inject_degraded());
        assert_eq!(f.tooltip_line(true), "Tetherly · 键鼠在 Mac · 输入钩子降级");
        assert_eq!(f.status_line(true), "键鼠在 Mac · 输入钩子降级");

        f.apply("input.changed", &json!({"seat": "local", "peer": null}));
        assert!(!f.inject_degraded());
        assert_eq!(
            f.tooltip_line(true),
            "Tetherly · 键鼠在本机（1 台设备在线）"
        );
        assert_eq!(f.status_line(true), "键鼠在本机");
    }
}
