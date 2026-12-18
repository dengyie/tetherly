// SPDX-License-Identifier: Apache-2.0 OR MIT
//! ADR-138 remote desktop session orchestration (controller side).
//!
//! `remote_session_start` chains the six steps the ADR freezes: polite
//! release of any roaming controller tunnel → session request/resp → screen
//! channel open + Start → Session-mode Enter (done by the resp handler) →
//! viewer subprocess spawn → heartbeat loop. The target-side receive path
//! lives in `runtime/input.rs`; this module owns the caller side.

use super::input::{ActiveRemoteSessionState, RemoteSessionState};
use super::*;
use tetherly_core::frame::InnerFrame;
use tetherly_core::{
    CoreError, DeviceId, InputKind, InputTunnelRole as CoreRole, RemoteSessionDirection,
    RemoteSessionPhase, RemoteSessionReason, RemoteSessionRequestFrame, RemoteSessionStateMachine,
    REVERSE_MIRROR_CAP,
};

/// Report returned by `POST /api/remote/session/start`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct RemoteSessionStartReport {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    /// Host physical resolution — the viewer viewport mapping baseline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_pid: Option<u32>,
    pub message: String,
    pub timestamp_ms: u64,
}

impl Node {
    /// True while this node owns an embedded-UI interactive remote desktop session.
    pub fn is_embedded_remote_session(&self) -> bool {
        self.shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_ref()
            .is_some_and(|s| s.embedded)
    }

    /// True ONLY when a non-embedded legacy full-grab remote desktop session
    /// (controller or target) is active and locks physical mouse/keyboard
    /// roaming. Returns `false` when idle or while an embedded-UI session runs.
    pub fn remote_session_locks_local_roaming(&self) -> bool {
        self.shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_ref()
            .is_some_and(|s| !s.embedded)
    }

    /// Target `peer_id` of an active embedded-UI remote desktop session, or `None`.
    pub fn embedded_remote_session_peer(&self) -> Option<String> {
        self.shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_ref()
            .filter(|s| s.embedded)
            .map(|s| s.state.peer_id.clone())
    }

    pub(super) fn clear_viewer_frame_buffers(&self) {
        *self.shared.screen_last_frame.lock().expect("last_frame") = None;
        self.shared
            .screen_last_h264
            .lock()
            .expect("last_h264")
            .clear();
        *self
            .shared
            .screen_last_h264_idr
            .lock()
            .expect("last_h264_idr") = None;
        self.shared
            .screen_h264_discontinuity
            .store(false, std::sync::atomic::Ordering::Release);
        self.shared
            .screen_h264_consumer_last_ms
            .store(0, std::sync::atomic::Ordering::Release);
        self.shared
            .screen_last_rx_codec_tag
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Throttled session liveness refresh driven by inbound peer traffic
    /// (e.g., active video frames on channel 45720) so receive-only sessions
    /// are not reaped by the idle sweep while media is flowing.
    pub(crate) fn touch_remote_session_for_peer_throttled(
        &self,
        peer_id: &str,
        last_touch_ms: &mut u64,
        interval_ms: u64,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        if now_ms.saturating_sub(*last_touch_ms) < interval_ms {
            return;
        }
        *last_touch_ms = now_ms;
        if let Ok(mut guard) = self.shared.remote_session.lock() {
            if let Some(session) = guard.as_mut() {
                if session.state.peer_id == peer_id {
                    session.state.last_activity_ms = now_ms;
                }
            }
        }
    }

    pub(super) fn reset_embedded_session_flags(&self) {
        self.shared
            .screen_embedded_viewer
            .store(false, std::sync::atomic::Ordering::Relaxed);
        *self.shared.remote_session_preset.lock().expect("rs_preset") = None;
        self.clear_viewer_frame_buffers();
    }

    pub(crate) fn authorize_reverse_mirror(
        &self,
        peer_id: DeviceId,
        session_id: String,
        allow_control: bool,
    ) {
        const REVERSE_MIRROR_AUTH_TTL_MS: u64 = 30_000;
        let now_ms = self.shared.clock.unix_ms();
        *self
            .shared
            .pending_reverse_mirror
            .lock()
            .expect("pending_reverse_mirror") = Some(PendingReverseMirror {
            peer_id,
            session_id,
            allow_control,
            expires_at_ms: now_ms.saturating_add(REVERSE_MIRROR_AUTH_TTL_MS),
            screen_attached: false,
            input_attached: false,
        });
    }

    pub(crate) fn clear_reverse_mirror(&self, session_id: Option<&str>) {
        let mut slot = self
            .shared
            .pending_reverse_mirror
            .lock()
            .expect("pending_reverse_mirror");
        if session_id.is_none()
            || slot
                .as_ref()
                .is_some_and(|p| Some(p.session_id.as_str()) == session_id)
        {
            *slot = None;
            self.shared.reverse_mirror_notify.notify_waiters();
        }
    }

    pub(crate) fn validate_reverse_mirror_attach(
        &self,
        peer: &DeviceId,
        session_id: &str,
        require_control: bool,
    ) -> bool {
        let now_ms = self.shared.clock.unix_ms();
        let slot = self
            .shared
            .pending_reverse_mirror
            .lock()
            .expect("pending_reverse_mirror");
        slot.as_ref().is_some_and(|p| {
            &p.peer_id == peer
                && p.session_id == session_id
                && now_ms <= p.expires_at_ms
                && (!require_control || p.allow_control)
        })
    }

    pub(crate) fn mark_reverse_mirror_attached(&self, session_id: &str, is_input: bool) {
        let mut slot = self
            .shared
            .pending_reverse_mirror
            .lock()
            .expect("pending_reverse_mirror");
        if let Some(p) = slot.as_mut() {
            if p.session_id == session_id {
                if is_input {
                    p.input_attached = true;
                } else {
                    p.screen_attached = true;
                }
                self.shared.reverse_mirror_notify.notify_waiters();
            }
        }
    }

    fn peer_needs_reverse_mirror(&self, peer_id: &DeviceId) -> bool {
        let live = self.shared.live.lock().expect("live");
        let Some(p) = live.get(peer_id) else {
            return false;
        };
        let has_cap = p.caps.iter().any(|c| c == REVERSE_MIRROR_CAP);
        let is_mobile = matches!(p.platform.to_ascii_lowercase().as_str(), "android" | "ios");
        has_cap && (p.screen_port.is_none() || is_mobile)
    }

    /// Controller side: open a remote desktop control session to `peer`.
    ///
    /// Keeps the original external-viewer behavior (`embedded_viewer = false`)
    /// for CLI / tests; the SPA and Tauri client call
    /// [`remote_session_start_with_options`](Self::remote_session_start_with_options)
    /// with `embedded_viewer = true`.
    pub async fn remote_session_start(
        &self,
        peer_query: &str,
        reason: RemoteSessionReason,
    ) -> Result<RemoteSessionStartReport, CoreError> {
        self.remote_session_start_with_options(peer_query, reason, false, None)
            .await
    }

    /// Controller side: open a remote desktop control session to `peer`,
    /// optionally using the embedded UI canvas viewer + H.264 preset.
    pub async fn remote_session_start_with_options(
        &self,
        peer_query: &str,
        reason: RemoteSessionReason,
        embedded_viewer: bool,
        preset: Option<&str>,
    ) -> Result<RemoteSessionStartReport, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        let peer_id = self.resolve_peer(peer_query)?;
        let peer_str = peer_id.to_string();

        // Single-session invariant: one session per node, either side.
        // CAS first and construct SessionStartGuard immediately before checking
        // `remote_session`, so an already-active failure never leaks `remote_session_starting`.
        if self
            .shared
            .remote_session_starting
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_err()
        {
            return Err(CoreError::InvalidPayload(
                "a remote desktop session is already starting".to_string(),
            ));
        }

        struct SessionStartGuard<'a> {
            node: &'a Node,
            session_id: Option<String>,
            peer_id: Option<DeviceId>,
            embedded: bool,
            request_sent: bool,
            committed: bool,
        }
        impl Drop for SessionStartGuard<'_> {
            fn drop(&mut self) {
                if !self.committed {
                    let cleared = if let Some(ref sid) = self.session_id {
                        let mut slot = self
                            .node
                            .shared
                            .remote_session
                            .lock()
                            .expect("remote_session");
                        if slot.as_ref().is_some_and(|s| &s.state.session_id == sid) {
                            *slot = None;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if cleared {
                        *self
                            .node
                            .shared
                            .remote_session_keymap
                            .lock()
                            .expect("rs_keymap") = None;
                        self.node
                            .shared
                            .remote_session_auto_allowed
                            .store(false, std::sync::atomic::Ordering::Release);
                    }
                    if self.embedded && self.session_id.is_some() {
                        self.node.close_remote_session_input();
                        self.node.reset_embedded_session_flags();
                    }
                    if let Some(ref sid) = self.session_id {
                        self.node.clear_reverse_mirror(Some(sid));
                    }
                    if self.request_sent && cleared {
                        if let (Some(sid), Some(peer)) =
                            (self.session_id.clone(), self.peer_id.clone())
                        {
                            let node = self.node.clone_handle();
                            let embedded = self.embedded;
                            let rt = tokio::runtime::Handle::try_current().ok().or_else(|| {
                                node.shared.rt_handle.lock().expect("rt_handle").clone()
                            });
                            if let Some(h) = rt {
                                h.spawn(async move {
                                    let close = tetherly_core::RemoteSessionCloseFrame {
                                        session_id: sid,
                                        reason: "viewer-side start cancelled".to_string(),
                                        timestamp_ms: node.shared.clock.unix_ms(),
                                    };
                                    if let Ok(inner) = close.to_frame() {
                                        let _ = node.send_to(&peer, inner).await;
                                    }
                                    let _ = node.screen_stop().await;
                                    if !embedded {
                                        let _ = node.input_stop().await;
                                    }
                                });
                            }
                        }
                    }
                }
                self.node
                    .shared
                    .remote_session_starting
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let mut start_guard = SessionStartGuard {
            node: self,
            session_id: None,
            peer_id: Some(peer_id.clone()),
            embedded: embedded_viewer,
            request_sent: false,
            committed: false,
        };

        let is_reverse_mirror = self.peer_needs_reverse_mirror(&peer_id);
        let effective_embedded = embedded_viewer || is_reverse_mirror;

        // Optimistically register as SessionController BEFORE releasing any
        // same-peer roaming tunnel across `.await` so racing peers see Busy and
        // `embedded_remote_session_peer()` blocks concurrent roaming dials to `peer_id`.
        let session_id = format!("rs_{}", now_ms);
        let my_id = self.shared.identity.device_id().to_string();
        {
            let mut slot = self.shared.remote_session.lock().expect("remote_session");
            if slot.is_some() {
                return Err(CoreError::InvalidPayload(
                    "a remote desktop session is already active".to_string(),
                ));
            }
            let mut sm = RemoteSessionStateMachine::new();
            sm.request_sent()
                .map_err(|e| CoreError::InvalidPayload(e.to_string()))?;
            *slot = Some(RemoteSessionState {
                state: ActiveRemoteSessionState {
                    session_id: session_id.clone(),
                    peer_id: peer_str.clone(),
                    role: CoreRole::SessionController,
                    direction: if is_reverse_mirror {
                        RemoteSessionDirection::PullMirror
                    } else {
                        RemoteSessionDirection::Standard
                    },
                    allow_control: true,
                    screen_width: 0,
                    screen_height: 0,
                    started_at_ms: now_ms,
                    last_activity_ms: now_ms,
                },
                machine: sm,
                embedded: effective_embedded,
            });
            start_guard.session_id = Some(session_id.clone());
            start_guard.embedded = effective_embedded;
        }

        // 1. Channel isolation / polite takeover:
        //    - Legacy non-embedded full-grab sessions take over the single
        //      roaming channel and release any existing Controller tunnel.
        //    - Embedded WebView sessions use a dedicated `RemoteSessionInputChannel`
        //      and NEVER touch physical roaming with other neighbors; only if a
        //      roaming tunnel or bare 45719 channel points to the SAME target peer
        //      `peer_id` do we release/drop that same-peer roaming link so `45719`
        //      `input_client_task` on the host does not collide.
        if !effective_embedded {
            if self.active_tunnel_role() == Some(CoreRole::Controller) {
                let _ = self
                    .input_tunnel_release(Some("remote session taking over"))
                    .await;
                self.record_audit(
                    AuditCategory::Config,
                    AuditSeverity::Info,
                    "remote_session_takeover_released",
                    Some(peer_str.clone()),
                    "Released local controller tunnel: remote session requested".to_string(),
                    true,
                );
            }
        } else {
            let same_tunnel = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel")
                .as_ref()
                .is_some_and(|s| s.peer_id == peer_str);
            let same_out_peer = self
                .shared
                .input_out_peer
                .lock()
                .expect("input_out_peer")
                .as_ref()
                .is_some_and(|p| p == &peer_id);
            if same_tunnel {
                let _ = self
                    .input_tunnel_release(Some("embedded remote session targeting same peer"))
                    .await;
            }
            if same_tunnel || same_out_peer {
                if self.input_engine_seat() == tetherly_core::CursorSeat::Remote
                    && self.shared.input_peer.lock().expect("input_peer").as_ref() == Some(&peer_id)
                {
                    self.rescue_seat_to_local(false);
                }
                {
                    let mut ip = self.shared.input_peer.lock().expect("input_peer");
                    if ip.as_ref() == Some(&peer_id) {
                        *ip = None;
                    }
                }
                if self
                    .shared
                    .input_out_peer
                    .lock()
                    .expect("input_out_peer")
                    .as_ref()
                    == Some(&peer_id)
                {
                    *self.shared.input_out.lock().expect("input_out") = None;
                    *self.shared.input_out_peer.lock().expect("input_out_peer") = None;
                }
            }
        }

        self.shared
            .screen_embedded_viewer
            .store(effective_embedded, std::sync::atomic::Ordering::Relaxed);
        *self.shared.remote_session_preset.lock().expect("rs_preset") = None;
        self.clear_viewer_frame_buffers();
        if effective_embedded {
            let want_playout = if preset.is_some_and(|p| p.trim().eq_ignore_ascii_case("sharp")) {
                tetherly_core::ScreenPlayoutMode::Adaptive
            } else {
                tetherly_core::ScreenPlayoutMode::ZeroLatency
            };
            self.screen_set_playout_mode(want_playout);
        }

        if is_reverse_mirror {
            self.authorize_reverse_mirror(peer_id.clone(), session_id.clone(), true);
        }

        // 2. Signaling (`remote_session` already reserved above before `.await`).
        let req = RemoteSessionRequestFrame {
            session_id: session_id.clone(),
            client_device_id: my_id,
            reason,
            timestamp_ms: now_ms,
            direction: is_reverse_mirror.then_some(RemoteSessionDirection::PullMirror),
            allow_control: is_reverse_mirror.then_some(true),
            screen_width: None,
            screen_height: None,
            keymap_profile: None,
        };
        let req_frame: InnerFrame = match req.to_frame() {
            Ok(f) => f,
            Err(e) => {
                *self.shared.remote_session.lock().expect("remote_session") = None;
                self.reset_embedded_session_flags();
                self.clear_reverse_mirror(Some(&session_id));
                return Err(e);
            }
        };
        if let Err(e) = self.send_to(&peer_id, req_frame).await {
            *self.shared.remote_session.lock().expect("remote_session") = None;
            self.reset_embedded_session_flags();
            self.clear_reverse_mirror(Some(&session_id));
            if effective_embedded {
                self.close_remote_session_input();
            }
            // Never leave a stale auto-allow latch from an earlier session
            // latched across unrelated attempts.
            self.shared
                .remote_session_auto_allowed
                .store(false, std::sync::atomic::Ordering::Relaxed);
            return Err(CoreError::InvalidPayload(format!(
                "failed to send remote session request: {e}"
            )));
        }
        start_guard.request_sent = true;

        // 3 & 4. Three startup modes:
        //    - Reverse-mirror (`is_reverse_mirror == true`): wait for mobile
        //      accept, then wait for mobile to reverse-dial 45720 + 45719.
        //    - Embedded (`embedded_viewer == true`): wait for accept, dial 45719.
        //    - Legacy (`embedded_viewer == false`): dial roaming 45719.
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_secs(if is_reverse_mirror { 20 } else { 5 });
        let resp_state = if is_reverse_mirror {
            let state = loop {
                let snap = self
                    .shared
                    .remote_session
                    .lock()
                    .expect("remote_session")
                    .as_ref()
                    .filter(|s| s.state.session_id == session_id)
                    .map(|s| (s.state.clone(), s.machine.phase));
                match snap {
                    None => {
                        self.close_remote_session_input();
                        self.reset_embedded_session_flags();
                        self.clear_reverse_mirror(Some(&session_id));
                        start_guard.request_sent = false;
                        return Err(CoreError::InvalidPayload(format!(
                            "remote mirror rejected or closed by peer {peer_str}"
                        )));
                    }
                    Some((
                        state,
                        RemoteSessionPhase::Streaming | RemoteSessionPhase::Controlling,
                    )) => {
                        break state;
                    }
                    Some(_) => {}
                }
                if std::time::Instant::now() > deadline {
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::PingTimeout);
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            };

            let attach_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let (scr_ok, inp_ok) = {
                    let slot = self
                        .shared
                        .pending_reverse_mirror
                        .lock()
                        .expect("pending_reverse_mirror");
                    match slot.as_ref().filter(|p| p.session_id == session_id) {
                        Some(p) => (p.screen_attached, p.input_attached),
                        None => (false, false),
                    }
                };
                if scr_ok && inp_ok {
                    break;
                }
                let still_alive = self
                    .shared
                    .remote_session
                    .lock()
                    .expect("remote_session")
                    .as_ref()
                    .is_some_and(|s| s.state.session_id == session_id);
                if !still_alive {
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::InvalidPayload(format!(
                        "remote mirror closed during attach by peer {peer_str}"
                    )));
                }
                if std::time::Instant::now() > attach_deadline {
                    if scr_ok {
                        break;
                    }
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::PingTimeout);
                }
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(50),
                    self.shared.reverse_mirror_notify.notified(),
                )
                .await;
            }
            self.shared
                .remote_session
                .lock()
                .expect("remote_session")
                .as_ref()
                .map(|s| s.state.clone())
                .unwrap_or(state)
        } else if embedded_viewer {
            let (state, resp_phase) = loop {
                let snap = self
                    .shared
                    .remote_session
                    .lock()
                    .expect("remote_session")
                    .as_ref()
                    .filter(|s| s.state.session_id == session_id)
                    .map(|s| (s.state.clone(), s.machine.phase));
                match snap {
                    None => {
                        self.close_remote_session_input();
                        self.reset_embedded_session_flags();
                        start_guard.request_sent = false;
                        return Err(CoreError::InvalidPayload(format!(
                            "remote session rejected or closed by peer {peer_str}"
                        )));
                    }
                    Some((state, phase))
                        if matches!(
                            phase,
                            RemoteSessionPhase::Streaming | RemoteSessionPhase::Controlling
                        ) =>
                    {
                        break (state, phase);
                    }
                    Some(_) => {}
                }
                if std::time::Instant::now() > deadline {
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::PingTimeout);
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            };

            if self.open_remote_session_input(&peer_id).await.is_err()
                || !self.remote_session_input_open_sync()
            {
                let mut last_err = Some(tetherly_net::NetError::Handshake);
                for _ in 0..3u8 {
                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    if self.open_remote_session_input(&peer_id).await.is_ok()
                        && self.remote_session_input_open_sync()
                    {
                        last_err = None;
                        break;
                    }
                }
                if let Some(e) = last_err {
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::InvalidPayload(format!(
                        "input channel open for session failed: {e}"
                    )));
                }
            }

            if resp_phase == RemoteSessionPhase::Streaming {
                if let Err(e) = self.send_remote_session_enter() {
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::InvalidPayload(format!(
                        "remote session enter failed: {e}"
                    )));
                }
                let transitioned = {
                    let mut guard = self.shared.remote_session.lock().expect("remote_session");
                    match guard.as_mut() {
                        Some(s) if s.state.session_id == session_id => {
                            if s.machine.phase == RemoteSessionPhase::Streaming {
                                let _ = s.machine.input_enabled();
                            }
                            Some(s.state.clone())
                        }
                        _ => None,
                    }
                };
                let Some(updated_state) = transitioned else {
                    self.close_remote_session_input();
                    self.reset_embedded_session_flags();
                    start_guard.request_sent = false;
                    return Err(CoreError::InvalidPayload(format!(
                        "remote session rejected or closed by peer {peer_str}"
                    )));
                };
                self.record_audit(
                    AuditCategory::Security,
                    AuditSeverity::Notice,
                    "remote_session_controlling",
                    Some(peer_str.clone()),
                    format!("Remote session {session_id} entered Controlling"),
                    true,
                );
                updated_state
            } else {
                state
            }
        } else {
            if self.open_input_settled(&peer_id).await.is_err() || !self.input_channel_open_sync() {
                let mut last_err = Some(tetherly_net::NetError::Handshake);
                for _ in 0..3u8 {
                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    if self.open_input_settled(&peer_id).await.is_ok()
                        && self.input_channel_open_sync()
                    {
                        last_err = None;
                        break;
                    }
                }
                if let Some(e) = last_err {
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::InvalidPayload(format!(
                        "input channel open for session failed: {e}"
                    )));
                }
            }

            loop {
                let snap = self
                    .shared
                    .remote_session
                    .lock()
                    .expect("remote_session")
                    .as_ref()
                    .filter(|s| s.state.session_id == session_id)
                    .map(|s| (s.state.clone(), s.machine.phase));
                match snap {
                    None => {
                        self.reset_embedded_session_flags();
                        start_guard.request_sent = false;
                        return Err(CoreError::InvalidPayload(format!(
                            "remote session rejected or closed by peer {peer_str}"
                        )));
                    }
                    Some((state, phase)) => {
                        if phase == RemoteSessionPhase::Controlling {
                            break state;
                        }
                    }
                }
                if std::time::Instant::now() > deadline {
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::PingTimeout);
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };

        // 5. Screen flow: dial the host's 45720 and ask it to stream. The
        //    host's accept already opened consent (auto-allow in the request
        //    handler), so Start proceeds without a manual allow click.
        //    Reuse a channel that is already open to this peer (an operator
        //    pre-dial, an earlier view) instead of stacking a second 45720
        //    connection: the replacement dial makes the old host-side loop
        //    tear down, and its exit can land between our allow and the new
        //    attach, wiping operator consent and refusing the session's Start
        //    (m6_7 part-2 CI race). A channel to a DIFFERENT peer is replaced
        //    — the session must ride a channel to its own host.
        if !is_reverse_mirror {
            let open_peer = self.shared.screen_peer.lock().expect("screen_peer").clone();
            let ctl_open = self.shared.screen_ctl.lock().await.is_some();
            if !(ctl_open && open_peer.as_ref() == Some(&peer_id)) {
                if let Err(e) = self.open_screen(&peer_id).await {
                    self.teardown_session_silent(&session_id).await;
                    start_guard.request_sent = false;
                    return Err(CoreError::InvalidPayload(format!("screen open: {e}")));
                }
            } else {
                self.clear_screen_last_error();
            }
        }
        self.clear_viewer_frame_buffers();
        if effective_embedded {
            let preset_req = tetherly_api::RemoteSessionPresetRequest {
                preset: Some(preset.unwrap_or("smooth").to_string()),
                ..Default::default()
            };
            if let Err(e) = self.screen_apply_remote_preset(&preset_req).await {
                self.teardown_session_silent(&session_id).await;
                start_guard.request_sent = false;
                return Err(e);
            }
        }
        if let Err(e) = self.screen_start().await {
            self.teardown_session_silent(&session_id).await;
            start_guard.request_sent = false;
            return Err(CoreError::InvalidPayload(format!("screen start: {e}")));
        }
        start_guard.committed = true;

        let viewer_pid = if effective_embedded {
            None
        } else {
            self.spawn_session_viewer(&peer_id)
        };
        self.spawn_session_heartbeat(&session_id);
        Ok(RemoteSessionStartReport {
            ok: true,
            session_id: Some(resp_state.session_id),
            peer_id: Some(resp_state.peer_id),
            screen_width: Some(resp_state.screen_width),
            screen_height: Some(resp_state.screen_height),
            viewer_pid,
            message: "remote session controlling".to_string(),
            timestamp_ms: self.shared.clock.unix_ms(),
        })
    }

    /// Controller side: gracefully end the active session (window close, Esc,
    /// REST stop). Idempotent — no session is a no-op report.
    pub async fn remote_session_stop(
        &self,
        reason: &str,
    ) -> Result<RemoteSessionStartReport, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        let state = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .clone();
        let Some(state) = state else {
            return Ok(RemoteSessionStartReport {
                ok: true,
                session_id: None,
                peer_id: None,
                screen_width: None,
                screen_height: None,
                viewer_pid: None,
                message: "no active remote session".to_string(),
                timestamp_ms: now_ms,
            });
        };
        let is_airplay =
            state.state.peer_id == "airplay" || state.state.session_id.starts_with("rs_airplay");
        if is_airplay {
            self.shared.airplay.stop();
        }
        let peer_id = DeviceId::parse(&state.peer_id).ok();
        *self.shared.remote_session.lock().expect("remote_session") = None;
        *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
        self.clear_reverse_mirror(Some(&state.session_id));
        self.reset_embedded_session_flags();
        self.clear_screen_last_error();
        if self
            .shared
            .remote_session_auto_allowed
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.shared.screen_engine.lock().expect("screen").revoke();
            let screen_state = self.screen_state();
            let allowed = matches!(
                screen_state,
                tetherly_core::ScreenState::Allowed | tetherly_core::ScreenState::Streaming
            );
            let screen_peer = self
                .shared
                .screen_peer
                .lock()
                .expect("screen_peer")
                .as_ref()
                .map(|p| p.to_string());
            self.emit(UiEvent::screen_state_changed(
                screen_state.as_str(),
                allowed,
                screen_peer,
            ));
        }

        if let Some(ref peer) = peer_id {
            let close = tetherly_core::RemoteSessionCloseFrame {
                session_id: state.session_id.clone(),
                reason: reason.to_string(),
                timestamp_ms: now_ms,
            };
            if let Ok(inner) = close.to_frame() {
                let _ = self.send_to(peer, inner).await;
            }
        }
        // Stop the screen flow and ONLY this session's input transport:
        // embedded sessions tear down `remote_session_input` and leave active
        // physical roaming untouched; target sessions exit only the peer's
        // inbound pump; legacy full-grab sessions tear down `input_stop`.
        if state.state.role.is_receiving() {
            self.exit_session_for_peer(peer_id.as_ref());
        } else if state.embedded {
            let _ = self.screen_stop().await;
            self.close_remote_session_input();
        } else {
            let _ = self.screen_stop().await;
            let _ = self.input_stop().await;
        }
        if state.state.role != CoreRole::SessionController {
            self.reset_screen_encoder_to_cfg();
        }

        self.record_audit(
            AuditCategory::Security,
            AuditSeverity::Notice,
            "remote_session_closed",
            Some(state.peer_id.clone()),
            format!("Remote session {} stopped: {reason}", state.session_id),
            true,
        );
        Ok(RemoteSessionStartReport {
            ok: true,
            session_id: Some(state.state.session_id.clone()),
            peer_id: Some(state.state.peer_id.clone()),
            screen_width: Some(state.state.screen_width),
            screen_height: Some(state.state.screen_height),
            viewer_pid: None,
            message: format!("remote session stopped: {reason}"),
            timestamp_ms: now_ms,
        })
    }

    /// Tear down an active remote desktop session if it currently belongs to `peer`.
    pub(crate) async fn teardown_remote_session_for_peer(&self, peer: &DeviceId, reason: &str) {
        let pending_matches = self
            .shared
            .pending_reverse_mirror
            .lock()
            .expect("pending_reverse_mirror")
            .as_ref()
            .is_some_and(|p| &p.peer_id == peer);
        if pending_matches {
            self.clear_reverse_mirror(None);
        }
        let matches = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_ref()
            .is_some_and(|s| s.state.peer_id == peer.as_str());
        if matches {
            let _ = self.remote_session_stop(reason).await;
        }
    }

    /// Validate and normalize viewer-originated Unicode text input (`RemoteInputItem::Text`).
    pub(crate) fn validate_remote_text(text: &str) -> Result<String, CoreError> {
        if text.is_empty() {
            return Err(CoreError::InvalidPayload(
                "text input must not be empty".to_string(),
            ));
        }
        if text.contains('\0') {
            return Err(CoreError::InvalidPayload(
                "text input must not contain NUL bytes".to_string(),
            ));
        }
        let normalized = text.replace("\r\n", "\n");
        if normalized.chars().count() > 256 {
            return Err(CoreError::InvalidPayload(
                "text input exceeds 256 characters".to_string(),
            ));
        }
        Ok(normalized)
    }

    /// Scale a single remote wheel axis delta with persistent fractional remainder
    /// accumulation (`wheel_speed < 1.0` accumulates across events until a whole
    /// detent is crossed).
    pub(crate) fn scale_remote_wheel_with_rem(delta: i16, speed: f64, rem: &mut f64) -> i16 {
        let delta = delta.clamp(-20, 20);
        if delta == 0 {
            return 0;
        }
        if (speed - 1.0).abs() > f64::EPSILON && speed > 0.0 {
            let total = (delta as f64) * speed + *rem;
            let whole = total.trunc().clamp(-120.0, 120.0);
            *rem = total.fract();
            whole as i16
        } else {
            *rem = 0.0;
            delta
        }
    }

    /// Best-effort peer platform string for a device id string (from live peers
    /// or persisted peer_platforms).
    pub(crate) fn peer_platform_by_str(&self, peer_id: &str) -> Option<String> {
        let id = DeviceId::parse(peer_id).ok()?;
        self.shared
            .live
            .lock()
            .ok()?
            .get(&id)
            .map(|p| p.platform.clone())
            .or_else(|| self.shared.peer_platforms.lock().ok()?.get(&id).cloned())
    }

    /// Resolve the automatic keymap profile name for `peer_id` based on the
    /// local/peer platform pair, or `None` if the peer's platform is unknown.
    pub(crate) fn auto_remote_session_keymap_for_peer(&self, peer_id: &str) -> Option<String> {
        let peer_os = self.peer_platform_by_str(peer_id)?;
        let probe = crate::store::InputTunnelPolicy {
            keymap: Some("auto".to_string()),
            ..crate::store::InputTunnelPolicy::default()
        };
        Some(probe.resolved_keymap_profile(Some(&peer_os)).name)
    }

    /// Resolve the active `KeyMapProfile` for the current remote desktop session.
    pub(crate) fn resolve_remote_session_keymap(&self) -> tetherly_core::KeyMapProfile {
        let configured = self
            .shared
            .remote_session_keymap
            .lock()
            .expect("rs_keymap")
            .clone();
        match configured.as_deref() {
            Some(name) if !name.eq_ignore_ascii_case("auto") => {
                tetherly_core::KeyMapProfile::from_preset(name).unwrap_or_default()
            }
            _ => {
                let peer_os = self
                    .shared
                    .remote_session
                    .lock()
                    .expect("remote_session")
                    .as_ref()
                    .map(|s| s.state.peer_id.clone())
                    .and_then(|pid| self.peer_platform_by_str(&pid));
                let probe = crate::store::InputTunnelPolicy {
                    keymap: Some("auto".to_string()),
                    ..crate::store::InputTunnelPolicy::default()
                };
                probe.resolved_keymap_profile(peer_os.as_deref())
            }
        }
    }

    /// Override the active remote desktop session keymap profile (`"auto"`,
    /// `"identity"`, `"mac_to_windows"`, `"windows_to_mac"`). Passing `None`
    /// leaves the current override untouched and returns it.
    pub fn set_remote_session_keymap_override(
        &self,
        keymap: Option<&str>,
    ) -> Result<Option<String>, CoreError> {
        let Some(raw) = keymap else {
            return Ok(self
                .shared
                .remote_session_keymap
                .lock()
                .expect("rs_keymap")
                .clone());
        };
        let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
        let next = if norm == "auto" {
            let peer_id = self
                .shared
                .remote_session
                .lock()
                .expect("remote_session")
                .as_ref()
                .map(|s| s.state.peer_id.clone());
            peer_id.and_then(|pid| self.auto_remote_session_keymap_for_peer(&pid))
        } else if let Some(profile) = tetherly_core::KeyMapProfile::from_preset(&norm) {
            Some(profile.name)
        } else {
            return Err(CoreError::InvalidPayload(format!(
                "unknown keymap '{raw}' (expected auto|identity|mac_to_windows|windows_to_mac)"
            )));
        };
        let active_ctrl = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_ref()
            .filter(|s| s.state.role == CoreRole::SessionController)
            .map(|s| s.embedded);
        if let Some(embedded) = active_ctrl {
            let current_keymap = self
                .shared
                .remote_session_keymap
                .lock()
                .expect("rs_keymap")
                .clone();
            if current_keymap != next {
                if embedded {
                    let _ = self.send_remote_session_input_items(&[
                        tetherly_api::RemoteInputItem::ReleaseAll,
                    ]);
                } else {
                    let wire_events = {
                        let mut engine = self.shared.input_engine.lock().expect("engine");
                        *self.shared.rd_wheel_rem.lock().expect("rd_wheel_rem") = (0.0, 0.0);
                        engine.refresh_remote_session();
                        engine.drain()
                    };
                    if !wire_events.is_empty() {
                        let _ = self.send_input_events(wire_events, "remote_session_keymap");
                    }
                }
            }
        }
        *self.shared.remote_session_keymap.lock().expect("rs_keymap") = next.clone();
        Ok(next)
    }

    /// Inject viewer-originated pointer/wheel/key events directly into an
    /// active `SessionController` channel without arming local OS hooks.
    pub fn remote_session_inject_input(
        &self,
        events: &[tetherly_api::RemoteInputItem],
    ) -> Result<u32, CoreError> {
        let (session_id, peer_id_str, embedded, allow_control) = {
            let guard = self.shared.remote_session.lock().expect("remote_session");
            match guard.as_ref() {
                Some(s) if s.state.role == CoreRole::SessionController => (
                    s.state.session_id.clone(),
                    s.state.peer_id.clone(),
                    s.embedded,
                    s.state.allow_control,
                ),
                Some(_) => {
                    return Err(CoreError::InvalidPayload(
                        "remote session is not in controller role".to_string(),
                    ));
                }
                None => {
                    return Err(CoreError::InvalidPayload(
                        "no active remote desktop session".to_string(),
                    ));
                }
            }
        };
        if !allow_control {
            return Err(CoreError::InvalidPayload(
                "remote session does not allow control".to_string(),
            ));
        }
        if events.is_empty() {
            return Ok(0);
        }
        if events.len() > tetherly_core::input::INPUT_BATCH_MAX {
            return Err(CoreError::InvalidPayload(format!(
                "input batch exceeds maximum {} items",
                tetherly_core::input::INPUT_BATCH_MAX
            )));
        }

        let has_text = events
            .iter()
            .any(|item| matches!(item, tetherly_api::RemoteInputItem::Text { .. }));
        if has_text {
            let peer_dev_id = DeviceId::parse(&peer_id_str)
                .map_err(|_| CoreError::InvalidPayload("invalid remote session peer id".into()))?;
            if !self.peer_has_cap(&peer_dev_id, tetherly_core::INPUT_UNICODE_CAP) {
                return Err(CoreError::InvalidPayload(
                    "remote peer does not support Unicode text input".to_string(),
                ));
            }
        }

        let mut normalized_texts = Vec::new();
        let mut total_expanded: usize = 0;
        for item in events {
            let expanded = match item {
                tetherly_api::RemoteInputItem::Text { text } => {
                    let norm = Self::validate_remote_text(text)?;
                    let chars = norm.chars().count();
                    normalized_texts.push(norm);
                    chars
                }
                tetherly_api::RemoteInputItem::Touch { action, .. } => {
                    if *action > tetherly_core::TOUCH_ACTION_CANCEL {
                        return Err(CoreError::InvalidPayload(format!(
                            "invalid touch action {action}"
                        )));
                    }
                    1
                }
                tetherly_api::RemoteInputItem::DeviceAction { action } => {
                    if !(1..=tetherly_core::DEVICE_ACTION_MAX).contains(action) {
                        return Err(CoreError::InvalidPayload(format!(
                            "invalid device action {action}"
                        )));
                    }
                    1
                }
                tetherly_api::RemoteInputItem::ReleaseAll => 3,
                _ => 1,
            };
            total_expanded = total_expanded.saturating_add(expanded);
            if total_expanded > 256 {
                return Err(CoreError::InvalidPayload(
                    "expanded input batch exceeds 256 wire events".to_string(),
                ));
            }
        }

        let count = if embedded {
            self.send_remote_session_input_items(events)?
        } else {
            let keymap = self.resolve_remote_session_keymap();
            let wheel_speed = self.policy_wheel_speed();
            let mut text_iter = normalized_texts.into_iter();
            let wire_events = {
                let mut engine = self.shared.input_engine.lock().expect("engine");
                let mut out = Vec::with_capacity(events.len() + 2);
                for item in events {
                    match item {
                        tetherly_api::RemoteInputItem::Move { x, y } => {
                            let cx = (*x).clamp(0, tetherly_core::SCREEN_UNITS);
                            let cy = (*y).clamp(0, tetherly_core::SCREEN_UNITS);
                            engine.set_remote_position(cx, cy);
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent::move_to(seq, cx, cy));
                        }
                        tetherly_api::RemoteInputItem::Button { mask, down } => {
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent::button(seq, *mask, *down));
                        }
                        tetherly_api::RemoteInputItem::Wheel { dx, dy } => {
                            let (sdx, sdy) = {
                                let mut rem =
                                    self.shared.rd_wheel_rem.lock().expect("rd_wheel_rem");
                                (
                                    Self::scale_remote_wheel_with_rem(*dx, wheel_speed, &mut rem.0),
                                    Self::scale_remote_wheel_with_rem(*dy, wheel_speed, &mut rem.1),
                                )
                            };
                            if sdx != 0 || sdy != 0 {
                                let seq = engine.next_seq();
                                engine.note_seq(seq);
                                out.push(tetherly_core::InputEvent::wheel(seq, sdx, sdy));
                            }
                        }
                        tetherly_api::RemoteInputItem::Key { code, down, mods } => {
                            let remapped = keymap.remap_vk(*code);
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent::key(
                                seq,
                                remapped,
                                *down,
                                mods.unwrap_or(0),
                            ));
                        }
                        tetherly_api::RemoteInputItem::Text { .. } => {
                            if let Some(norm) = text_iter.next() {
                                for ch_val in norm.chars() {
                                    let seq = engine.next_seq();
                                    engine.note_seq(seq);
                                    out.push(tetherly_core::InputEvent::unicode(
                                        seq,
                                        ch_val as u32,
                                    ));
                                }
                            }
                        }
                        tetherly_api::RemoteInputItem::ReleaseAll => {
                            *self.shared.rd_wheel_rem.lock().expect("rd_wheel_rem") = (0.0, 0.0);
                            engine.refresh_remote_session();
                            out.extend(engine.drain());
                        }
                        tetherly_api::RemoteInputItem::Touch {
                            pointer_id,
                            action,
                            x,
                            y,
                            pressure,
                        } => {
                            let p = pressure.unwrap_or(if *action <= 1 { 65535 } else { 0 });
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent {
                                seq,
                                kind: InputKind::Touch {
                                    pointer_id: *pointer_id,
                                    action: *action,
                                    x: (*x).clamp(0, tetherly_core::SCREEN_UNITS),
                                    y: (*y).clamp(0, tetherly_core::SCREEN_UNITS),
                                    pressure: p,
                                },
                            });
                        }
                        tetherly_api::RemoteInputItem::DeviceAction { action } => {
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent {
                                seq,
                                kind: InputKind::DeviceAction { action: *action },
                            });
                        }
                    }
                }
                out
            };
            let count = wire_events.len() as u32;
            if !wire_events.is_empty() {
                self.send_input_events(wire_events, "remote_session_input")?;
            }
            count
        };
        self.touch_remote_session(&session_id);
        Ok(count)
    }

    /// Send a multi-touch event over an active reverse-mirror / embedded session.
    pub fn remote_session_send_touch(
        &self,
        pointer_id: u8,
        action: u8,
        x: i32,
        y: i32,
        pressure: u16,
    ) -> Result<(), CoreError> {
        if action > tetherly_core::TOUCH_ACTION_CANCEL {
            return Err(CoreError::InvalidPayload(format!(
                "invalid touch action {action}"
            )));
        }
        let session_id = {
            let guard = self.shared.remote_session.lock().expect("remote_session");
            match guard.as_ref() {
                Some(s) if s.state.role == CoreRole::SessionController => {
                    s.state.session_id.clone()
                }
                _ => {
                    return Err(CoreError::InvalidPayload(
                        "no active controller remote session".to_string(),
                    ));
                }
            }
        };
        self.send_remote_session_raw_event(InputKind::Touch {
            pointer_id,
            action,
            x: x.clamp(0, tetherly_core::SCREEN_UNITS),
            y: y.clamp(0, tetherly_core::SCREEN_UNITS),
            pressure,
        })?;
        self.touch_remote_session(&session_id);
        Ok(())
    }

    /// Send a mobile hardware/navigation action over an active reverse-mirror session.
    pub fn remote_session_send_device_action(&self, action: u8) -> Result<(), CoreError> {
        if !(1..=tetherly_core::DEVICE_ACTION_MAX).contains(&action) {
            return Err(CoreError::InvalidPayload(format!(
                "invalid device action {action}"
            )));
        }
        let session_id = {
            let guard = self.shared.remote_session.lock().expect("remote_session");
            match guard.as_ref() {
                Some(s) if s.state.role == CoreRole::SessionController => {
                    s.state.session_id.clone()
                }
                _ => {
                    return Err(CoreError::InvalidPayload(
                        "no active controller remote session".to_string(),
                    ));
                }
            }
        };
        self.send_remote_session_raw_event(InputKind::DeviceAction { action })?;
        self.touch_remote_session(&session_id);
        Ok(())
    }

    /// Rich v1 status snapshot for `GET /api/v1/remote/session`.
    pub fn remote_session_status_v1(&self) -> tetherly_api::RemoteSessionStatus {
        let now_ms = self.shared.clock.unix_ms();
        let rx_stats = self.screen_rx_stats();
        let preset = self
            .shared
            .remote_session_preset
            .lock()
            .expect("rs_preset")
            .clone();
        let codec_tag = self
            .shared
            .screen_last_rx_codec_tag
            .load(std::sync::atomic::Ordering::Relaxed);
        let codec = match codec_tag {
            0 if rx_stats.received == 0 => None,
            0 => Some("raw".to_string()),
            t if t == tetherly_core::SCREEN_COMPRESS_ZSTD => Some("zstd".to_string()),
            t if t == tetherly_core::SCREEN_COMPRESS_H264 => Some("h264".to_string()),
            t if t == tetherly_core::SCREEN_COMPRESS_TILE_GRID => Some("tile_grid".to_string()),
            other => Some(format!("tag_{other}")),
        };
        let (frame_w, frame_h) = self
            .shared
            .screen_last_frame
            .lock()
            .expect("last_frame")
            .as_ref()
            .map(|f| (f.rect.w as u32, f.rect.h as u32))
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| (Some(w), Some(h)))
            .unwrap_or((None, None));
        let active_meta = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_ref()
            .map(|s| (s.state.direction, s.state.allow_control));
        let direction = active_meta.map(|(dir, _)| match dir {
            RemoteSessionDirection::Standard => "standard".to_string(),
            RemoteSessionDirection::PushMirror => "push_mirror".to_string(),
            RemoteSessionDirection::PullMirror => "pull_mirror".to_string(),
        });
        let allow_control = active_meta.map(|(_, ac)| ac);
        let rep = self.remote_session_report();
        let is_airplay = rep.peer_id.as_deref() == Some("airplay");
        let airplay_st = is_airplay.then(|| self.airplay_status_v1());
        let (frame_w, frame_h) = if let Some(ref st) = airplay_st {
            (
                (st.width > 0).then_some(st.width as u32).or(frame_w),
                (st.height > 0).then_some(st.height as u32).or(frame_h),
            )
        } else {
            (frame_w, frame_h)
        };
        let peer_platform = if is_airplay {
            Some("ios".to_string())
        } else {
            rep.peer_id
                .as_deref()
                .and_then(|pid| self.peer_platform_by_str(pid))
        };
        let peer_rtt_ms = rep.peer_id.as_deref().and_then(|pid| {
            let id = DeviceId::parse(pid).ok()?;
            self.live_peers()
                .into_iter()
                .find(|p| p.device_id == id)
                .and_then(|p| p.rtt_ms)
                .map(|ms| ms.min(u32::MAX as u64) as u32)
        });
        let rtt_ms = peer_rtt_ms.or_else(|| rx_stats.rtt_latest_us.map(|us| (us / 1000) as u32));
        tetherly_api::RemoteSessionStatus {
            ok: true,
            active: rep.session_id.is_some(),
            phase: rep.message.clone(),
            session_id: rep.session_id,
            peer_id: rep.peer_id,
            screen_width: frame_w.or(rep.screen_width),
            screen_height: frame_h.or(rep.screen_height),
            viewer_pid: rep.viewer_pid,
            preset,
            codec,
            keymap: self
                .shared
                .remote_session_keymap
                .lock()
                .expect("rs_keymap")
                .clone(),
            rtt_ms,
            rx_frames: rx_stats.received,
            rx_bytes: rx_stats.bytes,
            stream_error: self
                .shared
                .screen_last_error
                .lock()
                .ok()
                .and_then(|g| g.clone()),
            direction,
            allow_control,
            peer_platform,
            message: rep.message,
            timestamp_ms: now_ms,
        }
    }

    /// Pause/resume the controller-side session heartbeat loop. The heartbeat
    /// is what refreshes the host's session slot; pausing it is how "real
    /// silence" is simulated in tests (the idle-timeout floor is 10s, so a
    /// silent-but-refreshing session can never expire).
    pub fn set_session_heartbeat_paused(&self, paused: bool) {
        self.shared
            .session_heartbeat_paused
            .store(paused, std::sync::atomic::Ordering::Relaxed);
    }

    /// Status snapshot for `GET /api/remote/session`.
    pub fn remote_session_report(&self) -> RemoteSessionStartReport {
        let now_ms = self.shared.clock.unix_ms();
        match self.remote_session_status() {
            Some(state) => {
                let phase = self
                    .shared
                    .remote_session
                    .lock()
                    .expect("remote_session")
                    .as_ref()
                    .map(|s| s.machine.phase)
                    .unwrap_or(RemoteSessionPhase::Idle);
                RemoteSessionStartReport {
                    ok: true,
                    session_id: Some(state.session_id),
                    peer_id: Some(state.peer_id),
                    screen_width: Some(state.screen_width),
                    screen_height: Some(state.screen_height),
                    viewer_pid: None,
                    message: phase.as_str().to_string(),
                    timestamp_ms: now_ms,
                }
            }
            None => RemoteSessionStartReport {
                ok: true,
                session_id: None,
                peer_id: None,
                screen_width: None,
                screen_height: None,
                viewer_pid: None,
                message: RemoteSessionPhase::Idle.as_str().to_string(),
                timestamp_ms: now_ms,
            },
        }
    }

    /// Clear the session slot on controller-side start failures (used on
    /// screen/input failures). "Silent" means no report to the REST caller —
    /// it still notifies the peer with a Close so the host's single slot is
    /// freed; otherwise the host would stay Busy until its idle sweep.
    async fn teardown_session_silent(&self, session_id: &str) {
        let guard = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .clone();
        if let Some(state) = guard {
            if state.session_id == session_id {
                *self.shared.remote_session.lock().expect("remote_session") = None;
                *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
                self.clear_reverse_mirror(Some(session_id));
                self.reset_embedded_session_flags();
                self.shared
                    .remote_session_auto_allowed
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                if let Ok(peer) = DeviceId::parse(&state.peer_id) {
                    let close = tetherly_core::RemoteSessionCloseFrame {
                        session_id: state.session_id.clone(),
                        reason: "viewer-side setup failed".to_string(),
                        timestamp_ms: self.shared.clock.unix_ms(),
                    };
                    if let Ok(inner) = close.to_frame() {
                        let _ = self.send_to(&peer, inner).await;
                    }
                }
                let _ = self.screen_stop().await;
                if state.embedded {
                    self.close_remote_session_input();
                } else {
                    let _ = self.input_stop().await;
                }
            }
        }
    }

    /// Spawn `tetherly-viewer` for the session window. Returns its PID when
    /// the platform ships the AppKit viewer subprocess (macOS); CI/headless
    /// hosts report `None` and the session still works wire-side.
    fn spawn_session_viewer(&self, _peer: &DeviceId) -> Option<u32> {
        match crate::platform::spawn_remote_session_viewer() {
            Ok(pid) => Some(pid),
            Err(e) => {
                tracing::warn!("session viewer unavailable: {e}");
                None
            }
        }
    }

    /// Heartbeat loop: reuse `TYPE_INPUT_TUNNEL_HEARTBEAT` for session
    /// liveness. `idle_timeout_secs` (InputTunnelPolicy) governs both sides;
    /// the target's `remote_session_idle_check` force-closes on silence, and
    /// the heartbeat keeps both the target's session slot and this side's
    /// tunnel table fresh (`receive_input_tunnel_heartbeat` refreshes both).
    /// Consecutive send failures mean the peer link is gone and the target's
    /// own sweep may never reach us (its Close can be lost with the link), so
    /// after `HEARTBEAT_FAIL_LIMIT` failures the controller tears itself down
    /// instead of holding the slot (and the suppressed watcher) forever.
    pub(crate) fn spawn_session_heartbeat(&self, session_id: &str) {
        const HEARTBEAT_FAIL_LIMIT: u32 = 3;
        let node = self.clone_handle();
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(2));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut send_failures: u32 = 0;
            loop {
                ticker.tick().await;
                let alive = node
                    .shared
                    .remote_session
                    .lock()
                    .expect("remote_session")
                    .as_ref()
                    .is_some_and(|s| s.session_id == session_id);
                if !alive {
                    return;
                }
                if node
                    .shared
                    .session_heartbeat_paused
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    // Paused (tests simulate silence this way): skip the
                    // self-refresh AND the wire heartbeat so the target's
                    // idle sweep observes real silence.
                    continue;
                }
                node.touch_remote_session(&session_id);
                let hb = tetherly_core::InputTunnelHeartbeatFrame {
                    session_id: session_id.clone(),
                    seq: 0,
                    timestamp_ms: node.shared.clock.unix_ms(),
                };
                if let Ok(inner) = hb.to_frame() {
                    let peer = {
                        let guard = node.shared.remote_session.lock().expect("remote_session");
                        match guard.as_ref() {
                            Some(s) if s.session_id == session_id => {
                                DeviceId::parse(&s.peer_id).ok()
                            }
                            _ => None,
                        }
                    };
                    if let Some(peer) = peer {
                        match node.send_to(&peer, inner).await {
                            Ok(()) => send_failures = 0,
                            Err(e) => {
                                send_failures += 1;
                                tracing::warn!(
                                    "session {session_id}: heartbeat #{send_failures} to {peer} failed: {e}"
                                );
                                if send_failures >= HEARTBEAT_FAIL_LIMIT {
                                    tracing::warn!(
                                        "session {session_id}: peer unreachable after \
                                         {HEARTBEAT_FAIL_LIMIT} heartbeats — self-teardown"
                                    );
                                    node.teardown_session_silent(&session_id).await;
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        });
    }

    pub(crate) fn handle_airplay_exit(&self, airplay_session_id: &str, exit_err: Option<String>) {
        let cleared = {
            let mut guard = self.shared.remote_session.lock().expect("remote_session");
            if guard.as_ref().is_some_and(|s| {
                s.state.peer_id == "airplay" && s.state.session_id == airplay_session_id
            }) {
                *guard = None;
                true
            } else {
                false
            }
        };
        if cleared {
            *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
            self.reset_embedded_session_flags();
            if let Some(err) = exit_err {
                self.set_screen_last_error(err.clone());
                self.emit(UiEvent::Status {
                    message: format!("AirPlay sidecar exited: {err}"),
                });
            }
        } else {
            let non_airplay_active = self
                .shared
                .remote_session
                .lock()
                .expect("remote_session")
                .as_ref()
                .is_some_and(|s| s.state.peer_id != "airplay");
            if !non_airplay_active {
                self.shared
                    .screen_embedded_viewer
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.clear_viewer_frame_buffers();
                if let Some(err) = exit_err {
                    self.set_screen_last_error(err);
                }
            }
        }
    }

    /// Snapshot external GPL-isolated AirPlay 2 receiver sidecar status.
    pub fn airplay_status_v1(&self) -> tetherly_api::AirPlayStatus {
        let override_bin = self
            .shared
            .airplay_binary_override
            .lock()
            .expect("airplay_bin")
            .clone();
        let st = self
            .shared
            .airplay
            .status(self.data_dir(), override_bin.as_deref());
        tetherly_api::AirPlayStatus {
            available: st.available,
            binary_path: st.binary_path,
            running: st.running,
            service_name: st.service_name,
            rtp_port: st.rtp_port,
            frames_rx: st.frames_rx,
            width: st.width,
            height: st.height,
            last_error: st.last_error,
        }
    }

    fn handle_airplay_au(
        &self,
        session_id: &str,
        advertised_name: &str,
        announced: &std::sync::atomic::AtomicBool,
        au: crate::airplay::DepacketizedAu,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        let w = u32::from(au.width);
        let h = u32::from(au.height);
        let allow_push = {
            let mut guard = self.shared.remote_session.lock().expect("remote_session");
            match guard.as_mut() {
                Some(cur) if cur.state.peer_id != "airplay" => false,
                Some(cur) => {
                    if w > 0 && h > 0 {
                        cur.state.screen_width = w;
                        cur.state.screen_height = h;
                    }
                    cur.state.last_activity_ms = now_ms;
                    true
                }
                None => {
                    let mut sm = RemoteSessionStateMachine::new();
                    let _ = sm.request_received();
                    let _ = sm.accepted();
                    *guard = Some(RemoteSessionState {
                        state: crate::runtime::input::ActiveRemoteSessionState {
                            session_id: session_id.to_string(),
                            peer_id: "airplay".to_string(),
                            role: CoreRole::SessionController,
                            direction: RemoteSessionDirection::PushMirror,
                            allow_control: false,
                            screen_width: w,
                            screen_height: h,
                            started_at_ms: now_ms,
                            last_activity_ms: now_ms,
                        },
                        machine: sm,
                        embedded: true,
                    });
                    true
                }
            }
        };
        if !allow_push {
            return;
        }

        self.push_external_h264_frame(au.seq, au.width, au.height, au.is_idr, au.ts_us, au.annex_b);

        if w > 0 && h > 0 && !announced.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.emit(UiEvent::RemoteMirrorRequested {
                session_id: session_id.to_string(),
                peer_id: "airplay".to_string(),
                peer_name: advertised_name.to_string(),
                peer_platform: "ios".to_string(),
                allow_control: false,
                screen_width: w,
                screen_height: h,
                timestamp_ms: now_ms,
            });
        }
    }

    /// Start external AirPlay 2 sidecar (`uxplay-mini` / `uxplay`) streaming into
    /// Tetherly's H.264 viewer slot and opening a read-only floating phone mirror window.
    pub async fn airplay_start_v1(
        &self,
        service_name: Option<String>,
        binary_path: Option<String>,
    ) -> Result<tetherly_api::AirPlayStatus, CoreError> {
        let cleaned_bin = binary_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ref raw) = cleaned_bin {
            if !crate::airplay::is_valid_airplay_binary_path(std::path::Path::new(raw)) {
                return Err(CoreError::InvalidConfig(
                    "invalid AirPlay binary override: basename must be uxplay or uxplay-mini"
                        .to_string(),
                ));
            }
        }
        {
            *self
                .shared
                .airplay_binary_override
                .lock()
                .expect("airplay_bin") = cleaned_bin.clone();
        }

        static AIRPLAY_SESSION_SEQ: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let airplay_session_id = format!(
            "rs_airplay_{}",
            AIRPLAY_SESSION_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
        );

        let non_airplay_active = {
            let mut guard = self.shared.remote_session.lock().expect("remote_session");
            if guard.as_ref().is_some_and(|s| s.state.peer_id == "airplay") {
                *guard = None;
            }
            guard.as_ref().is_some_and(|s| s.state.peer_id != "airplay")
        };
        if !non_airplay_active {
            self.shared
                .screen_embedded_viewer
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.clear_viewer_frame_buffers();
        }

        let node = self.clone_handle();
        let node_exit = self.clone_handle();
        let advertised_name = service_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Tetherly AirPlay")
            .to_string();
        let announced = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sid_cb = airplay_session_id.clone();
        let sid_exit = airplay_session_id.clone();
        let start_res = self
            .shared
            .airplay
            .start_with_callbacks(
                self.data_dir(),
                service_name,
                cleaned_bin,
                Arc::new(move |au| {
                    if !node.shared.airplay.is_running() {
                        return;
                    }
                    node.handle_airplay_au(&sid_cb, &advertised_name, &announced, au);
                }),
                Some(Arc::new(move |exit_err| {
                    node_exit.handle_airplay_exit(&sid_exit, exit_err);
                })),
            )
            .await;
        let st = match start_res {
            Ok(st) => st,
            Err(e) => {
                if !non_airplay_active {
                    self.shared
                        .screen_embedded_viewer
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                }
                return Err(e);
            }
        };
        Ok(tetherly_api::AirPlayStatus {
            available: st.available,
            binary_path: st.binary_path,
            running: st.running,
            service_name: st.service_name,
            rtp_port: st.rtp_port,
            frames_rx: st.frames_rx,
            width: st.width,
            height: st.height,
            last_error: st.last_error,
        })
    }

    /// Stop the external AirPlay 2 sidecar and clear any synthetic `"airplay"` session.
    pub async fn airplay_stop_v1(&self) -> tetherly_api::AirPlayStatus {
        self.shared.airplay.stop();
        let should_clear = {
            let mut guard = self.shared.remote_session.lock().expect("remote_session");
            if guard.as_ref().is_some_and(|s| s.state.peer_id == "airplay") {
                *guard = None;
                true
            } else {
                false
            }
        };
        if should_clear {
            self.reset_embedded_session_flags();
        }
        self.airplay_status_v1()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::input::RemoteSessionInputChannel;
    use tetherly_core::{InputClient, InputEvent, InputKind, MemorySink, RemoteSessionRespFrame};

    #[tokio::test]
    async fn embedded_remote_session_initializes_keymap_and_override_works() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rs-keymap-init-override");
        let peer = DeviceId::from_id_pk(&[91u8; 32]);
        let mut pol = node.input_policy();
        pol.keymap = Some("windows_to_mac".to_string());
        node.set_input_policy(pol).unwrap();

        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_km_emb".into(),
                peer_id: peer.to_string(),
                role: CoreRole::SessionController,
                direction: RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 0,
                screen_height: 0,
                started_at_ms: 10,
                last_activity_ms: 10,
            },
            machine: sm,
            embedded: true,
        });

        node.receive_remote_session_resp(
            &peer,
            RemoteSessionRespFrame {
                session_id: "rs_km_emb".into(),
                accepted: true,
                reject_reason: None,
                screen_width: 1920,
                screen_height: 1080,
                keymap_profile: Some("mac_to_windows".into()),
                timestamp_ms: 20,
            },
        )
        .await;

        assert_eq!(
            node.remote_session_status_v1().keymap.as_deref(),
            Some("mac_to_windows")
        );
        // Embedded session must not leak its keymap into physical roaming.
        assert_eq!(node.policy_keymap_name().as_deref(), Some("windows_to_mac"));

        // Override to windows_to_mac, then None (no-op), then invalid (Err), then auto.
        assert_eq!(
            node.set_remote_session_keymap_override(Some("windows_to_mac"))
                .unwrap()
                .as_deref(),
            Some("windows_to_mac")
        );
        assert_eq!(
            node.remote_session_status_v1().keymap.as_deref(),
            Some("windows_to_mac")
        );
        assert_eq!(
            node.set_remote_session_keymap_override(None)
                .unwrap()
                .as_deref(),
            Some("windows_to_mac")
        );
        assert!(matches!(
            node.set_remote_session_keymap_override(Some("bogus_profile")),
            Err(CoreError::InvalidPayload(_))
        ));

        // Reset via "auto" with unknown peer platform clears override -> resolves to identity.
        assert_eq!(
            node.set_remote_session_keymap_override(Some("auto"))
                .unwrap(),
            None
        );
        assert_eq!(node.resolve_remote_session_keymap().name, "identity");

        // With a known peer platform, "auto" resolves the platform pair.
        node.shared
            .peer_platforms
            .lock()
            .unwrap()
            .insert(peer.clone(), "macos".to_string());
        let auto_res = node
            .set_remote_session_keymap_override(Some("auto"))
            .unwrap();
        #[cfg(windows)]
        assert_eq!(auto_res.as_deref(), Some("windows_to_mac"));
        #[cfg(target_os = "macos")]
        assert_eq!(auto_res.as_deref(), Some("identity"));
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = &auto_res;

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    fn live_peer_with_caps(id: &DeviceId, caps: Vec<String>) -> crate::runtime::trust::LivePeer {
        crate::runtime::trust::LivePeer {
            device_id: id.clone(),
            name: "peer".into(),
            platform: "windows".into(),
            addr: "127.0.0.1:45717".parse().unwrap(),
            handshake_hash: [0u8; 32],
            file_port: Some(45718),
            input_port: Some(45719),
            screen_port: Some(45720),
            caps,
            path: tetherly_core::PathKind::Lan,
            rtt_ms: Some(1),
            last_seen_ms: 1000,
        }
    }

    #[test]
    fn remote_session_input_remaps_keys_scales_wheel_and_emits_unicode_text() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rs-text-remap-wheel");
        let peer = DeviceId::from_id_pk(&[92u8; 32]);
        node.shared.live.lock().unwrap().insert(
            peer.clone(),
            live_peer_with_caps(&peer, vec![tetherly_core::INPUT_UNICODE_CAP.to_string()]),
        );
        let mut pol = node.input_policy();
        pol.wheel_speed = 2.0;
        node.set_input_policy(pol).unwrap();

        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        sm.accepted().unwrap();
        sm.input_enabled().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_input_fidelity".into(),
                peer_id: peer.to_string(),
                role: CoreRole::SessionController,
                direction: RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: true,
        });
        node.set_remote_session_keymap_override(Some("mac_to_windows"))
            .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(64);
        *node.shared.remote_session_input.lock().unwrap() = Some(RemoteSessionInputChannel {
            gen_id: 1,
            peer_id: peer,
            peer_addr: "127.0.0.1:45719".parse().unwrap(),
            tx,
            next_seq: 1,
            rem_x: 5000,
            rem_y: 5000,
            wheel_rem_x: 0.0,
            wheel_rem_y: 0.0,
        });

        // Invalid text payloads must fail with InvalidPayload.
        assert!(matches!(
            node.remote_session_inject_input(&[tetherly_api::RemoteInputItem::Text {
                text: String::new()
            }]),
            Err(CoreError::InvalidPayload(_))
        ));
        assert!(matches!(
            node.remote_session_inject_input(&[tetherly_api::RemoteInputItem::Text {
                text: "a\0b".to_string()
            }]),
            Err(CoreError::InvalidPayload(_))
        ));
        assert!(matches!(
            node.remote_session_inject_input(&[tetherly_api::RemoteInputItem::Text {
                text: "x".repeat(257)
            }]),
            Err(CoreError::InvalidPayload(_))
        ));
        // Expanded batch > 256 wire events must fail with InvalidPayload.
        assert!(matches!(
            node.remote_session_inject_input(&[
                tetherly_api::RemoteInputItem::Key {
                    code: 0x41,
                    down: true,
                    mods: Some(0),
                },
                tetherly_api::RemoteInputItem::Text {
                    text: "x".repeat(256)
                },
            ]),
            Err(CoreError::InvalidPayload(_))
        ));

        // Valid Key (VK_LWIN -> VK_LCONTROL under mac_to_windows), Wheel (2.0x), and Text ("Hi\r\n中😀" -> "\r\n" normalized to "\n").
        let sent = node
            .remote_session_inject_input(&[
                tetherly_api::RemoteInputItem::Key {
                    code: tetherly_core::VK_LWIN,
                    down: true,
                    mods: Some(0),
                },
                tetherly_api::RemoteInputItem::Wheel { dx: 1, dy: -3 },
                tetherly_api::RemoteInputItem::Text {
                    text: "Hi\r\n中😀".to_string(),
                },
            ])
            .unwrap();
        assert_eq!(sent, 7);

        // Fractional wheel_speed < 1.0 accumulates across ticks via ch.wheel_rem_x/y.
        let mut pol = node.input_policy();
        pol.wheel_speed = 0.5;
        node.set_input_policy(pol).unwrap();
        // Immediate delta == 0 yields 0 without emitting.
        assert_eq!(
            node.remote_session_inject_input(&[tetherly_api::RemoteInputItem::Wheel {
                dx: 0,
                dy: 0,
            }])
            .unwrap(),
            0
        );
        // First 0.5 tick accumulates 0.5 -> emits 0 frames.
        assert_eq!(
            node.remote_session_inject_input(&[tetherly_api::RemoteInputItem::Wheel {
                dx: 0,
                dy: 1,
            }])
            .unwrap(),
            0
        );
        // Second 0.5 tick crosses 1.0 -> emits 1 frame with dy = 1.
        assert_eq!(
            node.remote_session_inject_input(&[tetherly_api::RemoteInputItem::Wheel {
                dx: 0,
                dy: 1,
            }])
            .unwrap(),
            1
        );

        let mut client = InputClient::new(MemorySink::default());
        client.apply(InputEvent::enter(1)).unwrap();
        let mut seq_offset = 1u64;
        while let Ok(frame) = rx.try_recv() {
            let mut ev = InputEvent::from_frame(&frame).unwrap();
            seq_offset += 1;
            ev.seq = seq_offset;
            client.apply(ev).unwrap();
        }
        let sink = client.sink();
        assert!(sink.applied.iter().any(|k| matches!(
            k,
            InputKind::Key {
                code,
                down: true,
                ..
            } if *code == tetherly_core::VK_LCONTROL
        )));
        assert!(sink
            .applied
            .iter()
            .any(|k| matches!(k, InputKind::Wheel { dx: 2, dy: -6 })));
        assert!(sink
            .applied
            .iter()
            .any(|k| matches!(k, InputKind::Wheel { dx: 0, dy: 1 })));
        assert_eq!(
            sink.unicode_chars,
            vec![
                'H' as u32,
                'i' as u32,
                '\n' as u32,
                '中' as u32,
                '😀' as u32
            ]
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn remote_session_text_requires_unicode_cap_and_chunks_256_chars() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rs-unicode-cap-chunk");
        let peer = DeviceId::from_id_pk(&[94u8; 32]);
        node.shared
            .live
            .lock()
            .unwrap()
            .insert(peer.clone(), live_peer_with_caps(&peer, Vec::new()));

        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        sm.accepted().unwrap();
        sm.input_enabled().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_cap_gate".into(),
                peer_id: peer.to_string(),
                role: CoreRole::SessionController,
                direction: RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: true,
        });

        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(256);
        *node.shared.remote_session_input.lock().unwrap() = Some(RemoteSessionInputChannel {
            gen_id: 1,
            peer_id: peer.clone(),
            peer_addr: "127.0.0.1:45719".parse().unwrap(),
            tx,
            next_seq: 1,
            rem_x: 5000,
            rem_y: 5000,
            wheel_rem_x: 0.0,
            wheel_rem_y: 0.0,
        });

        // Without INPUT_UNICODE_CAP, Text is rejected while Move still succeeds.
        let err = node
            .remote_session_inject_input(&[tetherly_api::RemoteInputItem::Text {
                text: "hello".to_string(),
            }])
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidPayload(_)));
        assert_eq!(
            node.remote_session_inject_input(&[tetherly_api::RemoteInputItem::Move {
                x: 1000,
                y: 2000,
            }])
            .unwrap(),
            1
        );

        // Grant INPUT_UNICODE_CAP and verify a 256-char Text succeeds in bounded chunks
        // even with the prior Move queued (draining concurrently / or 255-char alongside Move).
        node.shared.live.lock().unwrap().insert(
            peer.clone(),
            live_peer_with_caps(&peer, vec![tetherly_core::INPUT_UNICODE_CAP.to_string()]),
        );
        let sent = node
            .remote_session_inject_input(&[tetherly_api::RemoteInputItem::Text {
                text: "a".repeat(255),
            }])
            .unwrap();
        assert_eq!(sent, 255);
        let mut received = 0usize;
        while rx.try_recv().is_ok() {
            received += 1;
        }
        assert_eq!(received, 256);

        // Changing keymap override flushes ReleaseAll (Leave+Enter+Move) BEFORE updating keymap.
        node.set_remote_session_keymap_override(Some("mac_to_windows"))
            .unwrap();
        let mut kinds = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            kinds.push(InputEvent::from_frame(&frame).unwrap().kind);
        }
        assert_eq!(
            kinds,
            vec![
                InputKind::Leave,
                InputKind::Enter,
                InputKind::Move { x: 1000, y: 2000 },
            ]
        );

        // Host exit_session_for_peer clears screen_active_display_rect and input_sink target rect.
        *node.shared.screen_active_display_rect.lock().unwrap() = Some((1920, 0, 1920, 1080));
        node.shared
            .input_sink
            .lock()
            .unwrap()
            .set_target_monitor_rect(Some((1920, 0, 1920, 1080)));
        node.exit_session_for_peer(Some(&peer));
        assert_eq!(
            *node.shared.screen_active_display_rect.lock().unwrap(),
            None
        );
        assert_eq!(node.input_sink_snapshot().target_monitor_rect, None);

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn non_embedded_remote_session_inject_input_remaps_scales_wheel_and_emits_unicode() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rs-non-emb-fidelity");
        let peer = DeviceId::from_id_pk(&[93u8; 32]);
        node.shared.live.lock().unwrap().insert(
            peer.clone(),
            live_peer_with_caps(&peer, vec![tetherly_core::INPUT_UNICODE_CAP.to_string()]),
        );
        let mut pol = node.input_policy();
        pol.wheel_speed = 2.0;
        node.set_input_policy(pol).unwrap();

        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        sm.accepted().unwrap();
        sm.input_enabled().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_non_emb".into(),
                peer_id: peer.to_string(),
                role: CoreRole::SessionController,
                direction: RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: false,
        });
        node.set_remote_session_keymap_override(Some("windows_to_mac"))
            .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(64);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_out_peer.lock().unwrap() = Some(peer);

        let sent = node
            .remote_session_inject_input(&[
                tetherly_api::RemoteInputItem::Key {
                    code: tetherly_core::VK_LCONTROL,
                    down: true,
                    mods: Some(0),
                },
                tetherly_api::RemoteInputItem::Wheel { dx: 0, dy: 2 },
                tetherly_api::RemoteInputItem::Text {
                    text: "测\r\n".to_string(),
                },
            ])
            .unwrap();
        assert_eq!(sent, 4);

        let mut client = InputClient::new(MemorySink::default());
        client.apply(InputEvent::enter(1)).unwrap();
        let mut seq_offset = 1u64;
        while let Ok(frame) = rx.try_recv() {
            let mut ev = InputEvent::from_frame(&frame).unwrap();
            seq_offset += 1;
            ev.seq = seq_offset;
            client.apply(ev).unwrap();
        }
        let sink = client.sink();
        assert!(sink.applied.iter().any(|k| matches!(
            k,
            InputKind::Key {
                code,
                down: true,
                ..
            } if *code == tetherly_core::VK_LWIN
        )));
        assert!(sink
            .applied
            .iter()
            .any(|k| matches!(k, InputKind::Wheel { dx: 0, dy: 4 })));
        assert_eq!(sink.unicode_chars, vec!['测' as u32, '\n' as u32]);

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    fn ephemeral_test_cfg(name: &str) -> (NodeConfig, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-rs-test-{name}-{}-{}",
            std::process::id(),
            tetherly_core::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            name: name.into(),
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            advertise: false,
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            reconnect: false,
            ..NodeConfig::default()
        };
        (cfg, dir)
    }

    #[tokio::test]
    async fn client_pump_syncs_target_monitor_rect_and_unicode_stats() {
        let (host_cfg, d_host) = ephemeral_test_cfg("cp-rect-host");
        let host = Node::start(host_cfg).unwrap();
        let host_run = host.clone_handle();
        tokio::spawn(async move {
            let _ = host_run.run().await;
        });

        let (ctrl_cfg, d_ctrl) = ephemeral_test_cfg("cp-rect-ctrl");
        let ctrl = Node::start(ctrl_cfg).unwrap();
        let ctrl_run = ctrl.clone_handle();
        tokio::spawn(async move {
            let _ = ctrl_run.run().await;
        });

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while (host.control_port() == 0 || host.input_port() == 0)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let pin = [8, 8, 8, 8, 8, 8, 8, 8];
        host.set_pin(pin);
        ctrl.set_pin(pin);
        ctrl.dial(host.control_addr()).await.unwrap();
        let host_id = host.identity().device_id().clone();
        let ctrl_id = ctrl.identity().device_id().clone();

        let cap_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < cap_deadline {
            if ctrl
                .shared
                .live
                .lock()
                .unwrap()
                .get(&host_id)
                .and_then(|l| l.input_port)
                .is_some()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }

        let mut sm = RemoteSessionStateMachine::new();
        sm.request_received().unwrap();
        sm.accepted().unwrap();
        *host.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_cp_rect".into(),
                peer_id: ctrl_id.to_string(),
                role: CoreRole::SessionTarget,
                direction: RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: false,
        });
        *host.shared.screen_active_display_rect.lock().unwrap() = Some((1920, 0, 1920, 1080));

        ctrl.open_remote_session_input(&host_id).await.unwrap();
        ctrl.send_remote_session_enter().unwrap();
        ctrl.send_remote_session_input_items(&[
            tetherly_api::RemoteInputItem::Move { x: 2500, y: 5000 },
            tetherly_api::RemoteInputItem::Text {
                text: "中😀".to_string(),
            },
        ])
        .unwrap();

        let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let snap = host.input_sink_snapshot();
            if snap.unicode_chars == vec!['中' as u32, '😀' as u32]
                && snap.target_monitor_rect == Some((1920, 0, 1920, 1080))
            {
                break;
            }
            if tokio::time::Instant::now() > dl {
                panic!("host did not receive rect/unicode: {snap:?}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert!(
            host.shared
                .input_rx_keys
                .load(std::sync::atomic::Ordering::SeqCst)
                >= 2
        );

        // Clearing SessionTarget (roaming mode) resets target_monitor_rect to None on next Move.
        *host.shared.remote_session.lock().unwrap() = None;
        ctrl.send_remote_session_input_items(&[tetherly_api::RemoteInputItem::Move {
            x: 3000,
            y: 3000,
        }])
        .unwrap();
        let dl2 = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while host.input_sink_snapshot().target_monitor_rect.is_some()
            && tokio::time::Instant::now() < dl2
        {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert_eq!(host.input_sink_snapshot().target_monitor_rect, None);

        host.shutdown();
        ctrl.shutdown();
        let _ = std::fs::remove_dir_all(d_host);
        let _ = std::fs::remove_dir_all(d_ctrl);
    }

    #[tokio::test]
    async fn airplay_au_guards_non_airplay_session_and_waits_for_nonzero_dims() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("airplay-guard");
        let mut events = node.subscribe();
        let announced = std::sync::atomic::AtomicBool::new(false);

        // 1. Non-AirPlay session active -> AU must be skipped completely.
        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_android_1".into(),
                peer_id: "tdev_android".into(),
                role: CoreRole::SessionController,
                direction: RemoteSessionDirection::PushMirror,
                allow_control: true,
                screen_width: 1080,
                screen_height: 2400,
                started_at_ms: 100,
                last_activity_ms: 100,
            },
            machine: sm,
            embedded: true,
        });
        node.handle_airplay_au(
            "rs_airplay_1",
            "iPhone",
            &announced,
            crate::airplay::DepacketizedAu {
                seq: 1,
                width: 1170,
                height: 2532,
                is_idr: true,
                ts_us: 0,
                annex_b: vec![0, 0, 0, 1, 0x65, 0x88],
            },
        );
        assert!(!announced.load(std::sync::atomic::Ordering::Acquire));
        assert!(node.shared.screen_last_h264.lock().unwrap().is_empty());

        // 2. Idle -> 0x0 AU pushes frame but does NOT emit RemoteMirrorRequested yet.
        *node.shared.remote_session.lock().unwrap() = None;
        node.handle_airplay_au(
            "rs_airplay_1",
            "iPhone",
            &announced,
            crate::airplay::DepacketizedAu {
                seq: 2,
                width: 0,
                height: 0,
                is_idr: false,
                ts_us: 1000,
                annex_b: vec![0, 0, 0, 1, 0x41, 0x01],
            },
        );
        assert!(!announced.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(node.shared.screen_last_h264.lock().unwrap().len(), 1);

        // 3. Real dimensions arrive -> emits RemoteMirrorRequested with rs_airplay_1.
        node.handle_airplay_au(
            "rs_airplay_1",
            "iPhone",
            &announced,
            crate::airplay::DepacketizedAu {
                seq: 3,
                width: 1170,
                height: 2532,
                is_idr: true,
                ts_us: 2000,
                annex_b: vec![0, 0, 0, 1, 0x65, 0x99],
            },
        );
        assert!(announced.load(std::sync::atomic::Ordering::Acquire));
        let ev = tokio::time::timeout(std::time::Duration::from_millis(200), events.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            UiEvent::RemoteMirrorRequested {
                session_id,
                peer_id,
                screen_width,
                screen_height,
                ..
            } => {
                assert_eq!(session_id, "rs_airplay_1");
                assert_eq!(peer_id, "airplay");
                assert_eq!(screen_width, 1170);
                assert_eq!(screen_height, 2532);
            }
            other => panic!("expected RemoteMirrorRequested, got {other:?}"),
        }

        // 4. Stopping airplay session via remote_session_stop clears session + IDR cache.
        let rep = node.remote_session_stop("test done").await.unwrap();
        assert_eq!(rep.session_id.as_deref(), Some("rs_airplay_1"));
        assert!(node.shared.remote_session.lock().unwrap().is_none());
        assert!(node.shared.screen_last_h264_idr.lock().unwrap().is_none());

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn same_peer_mirror_is_superseded_by_standard_request_while_other_peer_gets_busy() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("mirror-handoff");
        {
            let mut pol = node.shared.input_policy.lock().unwrap();
            pol.enabled = true;
            pol.allow_inbound_control = true;
        }
        let phone = DeviceId::from_id_pk(&[77u8; 32]);
        let other = DeviceId::from_id_pk(&[78u8; 32]);
        let (phone_tx, mut phone_rx) = tokio::sync::mpsc::channel(16);
        let (other_tx, mut other_rx) = tokio::sync::mpsc::channel(16);
        {
            let mut sessions = node.shared.sessions.lock().await;
            sessions.insert(phone.clone(), phone_tx);
            sessions.insert(other.clone(), other_tx);
        }
        {
            let mut trust = node.shared.trust.lock().unwrap();
            trust.peers.insert(
                phone.clone(),
                tetherly_core::TrustedPeer {
                    device_id: phone.clone(),
                    id_pk: [77u8; 32],
                    n_pk: [77u8; 32],
                    alias: "phone".into(),
                    paired_at: 1,
                    revoked: false,
                },
            );
            trust.peers.insert(
                other.clone(),
                tetherly_core::TrustedPeer {
                    device_id: other.clone(),
                    id_pk: [78u8; 32],
                    n_pk: [78u8; 32],
                    alias: "other".into(),
                    paired_at: 1,
                    revoked: false,
                },
            );
        }

        // Seed active PushMirror session for `phone`.
        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "mirror_phone_1".into(),
                peer_id: phone.to_string(),
                role: CoreRole::SessionController,
                direction: RemoteSessionDirection::PushMirror,
                allow_control: true,
                screen_width: 864,
                screen_height: 1920,
                started_at_ms: 100,
                last_activity_ms: 100,
            },
            machine: sm,
            embedded: true,
        });

        // 1. Different peer requesting Standard while `phone` is mirroring must still get Busy.
        let other_req = RemoteSessionRequestFrame {
            session_id: "rd_other_1".into(),
            client_device_id: other.to_string(),
            reason: RemoteSessionReason::UserInitiated,
            timestamp_ms: 200,
            direction: None,
            allow_control: None,
            screen_width: None,
            screen_height: None,
            keymap_profile: None,
        };
        node.receive_remote_session_request(&other, other_req).await;
        assert_eq!(
            node.shared
                .remote_session
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.state.session_id.as_str()),
            Some("mirror_phone_1")
        );
        let other_frame = other_rx.try_recv().expect("other peer receives Busy resp");
        let other_resp = tetherly_core::RemoteSessionRespFrame::from_frame(&other_frame)
            .expect("decode Busy resp");
        assert!(!other_resp.accepted);
        assert_eq!(other_resp.reject_reason.as_deref(), Some("Busy"));

        // 2. Same `phone` switching directly to Standard supersedes its PushMirror session cleanly.
        let phone_req = RemoteSessionRequestFrame {
            session_id: "rd_phone_2".into(),
            client_device_id: phone.to_string(),
            reason: RemoteSessionReason::UserInitiated,
            timestamp_ms: 300,
            direction: None,
            allow_control: None,
            screen_width: None,
            screen_height: None,
            keymap_profile: None,
        };
        node.receive_remote_session_request(&phone, phone_req).await;
        let guard = node.shared.remote_session.lock().unwrap();
        let active = guard.as_ref().expect("phone Standard session accepted");
        assert_eq!(active.state.session_id, "rd_phone_2");
        assert_eq!(active.state.role, CoreRole::SessionTarget);
        assert_eq!(active.state.direction, RemoteSessionDirection::Standard);
        drop(guard);
        let phone_frame = phone_rx.try_recv().expect("phone receives accepted resp");
        let phone_resp = tetherly_core::RemoteSessionRespFrame::from_frame(&phone_frame)
            .expect("decode accept resp");
        assert!(phone_resp.accepted);
        assert_eq!(phone_resp.session_id, "rd_phone_2");

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn stale_reverse_mirror_is_cleaned_up_on_screen_disconnect_without_affecting_standard() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("mirror-disconnect-cleanup");
        let phone = DeviceId::from_id_pk(&[81u8; 32]);

        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "mirror_disc_1".into(),
                peer_id: phone.to_string(),
                role: CoreRole::SessionController,
                direction: RemoteSessionDirection::PushMirror,
                allow_control: true,
                screen_width: 864,
                screen_height: 1920,
                started_at_ms: 100,
                last_activity_ms: 100,
            },
            machine: sm,
            embedded: true,
        });
        node.authorize_reverse_mirror(phone.clone(), "mirror_disc_1".into(), true);

        let cleared_id = node.cleanup_stale_reverse_mirror_for_peer(&phone, "eof");
        assert_eq!(cleared_id.as_deref(), Some("mirror_disc_1"));
        assert!(node.shared.remote_session.lock().unwrap().is_none());
        assert!(!node.validate_reverse_mirror_attach(&phone, "mirror_disc_1", false));

        // Non-mirror Standard session must not be cleared by reverse-mirror disconnect cleanup.
        let mut sm2 = RemoteSessionStateMachine::new();
        sm2.request_received().unwrap();
        sm2.accepted().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "std_keep_1".into(),
                peer_id: phone.to_string(),
                role: CoreRole::SessionTarget,
                direction: RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 200,
                last_activity_ms: 200,
            },
            machine: sm2,
            embedded: false,
        });
        assert!(node
            .cleanup_stale_reverse_mirror_for_peer(&phone, "eof")
            .is_none());
        assert_eq!(
            node.shared
                .remote_session
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.state.session_id.as_str()),
            Some("std_keep_1")
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn inbound_tunnel_and_video_activity_prevent_idle_kill_and_sweep_clears_reverse_mirror() {
        let (node, dir, clock) = crate::runtime::clipboard_policy_tests::temp_test_node_tweaked(
            "idle-activity",
            1_000,
            |_| {},
        );
        let phone = DeviceId::from_id_pk(&[83u8; 32]);
        let mut sm = RemoteSessionStateMachine::new();
        sm.request_received().unwrap();
        sm.accepted().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_act_1".into(),
                peer_id: phone.to_string(),
                role: CoreRole::SessionTarget,
                direction: RemoteSessionDirection::PushMirror,
                allow_control: true,
                screen_width: 1080,
                screen_height: 2400,
                started_at_ms: 1_000,
                last_activity_ms: 1_000,
            },
            machine: sm,
            embedded: true,
        });
        node.authorize_reverse_mirror(phone.clone(), "rs_act_1".into(), true);

        // 1. Advancing past 300s idle limit -> note_inbound_tunnel_activity refreshes remote_session too.
        clock.set(305_000);
        node.note_inbound_tunnel_activity(&phone.to_string());
        assert!(!node.remote_session_idle_check());
        assert_eq!(
            node.shared
                .remote_session
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .state
                .last_activity_ms,
            305_000
        );

        // 2. Throttled video touch skips within 5s and updates after >=5s.
        let mut last_touch = 0u64;
        clock.set(310_000);
        node.touch_remote_session_for_peer_throttled(&phone.to_string(), &mut last_touch, 5_000);
        assert_eq!(last_touch, 310_000);
        assert_eq!(
            node.shared
                .remote_session
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .state
                .last_activity_ms,
            310_000
        );

        clock.set(312_000);
        node.touch_remote_session_for_peer_throttled(&phone.to_string(), &mut last_touch, 5_000);
        assert_eq!(last_touch, 310_000);
        assert_eq!(
            node.shared
                .remote_session
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .state
                .last_activity_ms,
            310_000
        );

        clock.set(315_000);
        node.touch_remote_session_for_peer_throttled(&phone.to_string(), &mut last_touch, 5_000);
        assert_eq!(last_touch, 315_000);
        assert_eq!(
            node.shared
                .remote_session
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .state
                .last_activity_ms,
            315_000
        );

        // 3. Idle sweep after 301s of true silence tears down session and clears pending reverse mirror.
        clock.set(616_000);
        assert!(node.remote_session_idle_check());
        assert!(node.shared.remote_session.lock().unwrap().is_none());
        assert!(!node.validate_reverse_mirror_attach(&phone, "rs_act_1", false));

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn push_mirror_accept_spawns_heartbeat_that_reaches_peer() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("mirror-hb-spawn");
        {
            let mut pol = node.shared.input_policy.lock().unwrap();
            pol.enabled = true;
            pol.allow_inbound_control = true;
        }
        let phone = DeviceId::from_id_pk(&[84u8; 32]);
        let (phone_tx, mut phone_rx) = tokio::sync::mpsc::channel(16);
        {
            let mut sessions = node.shared.sessions.lock().await;
            sessions.insert(phone.clone(), phone_tx);
        }
        {
            let mut trust = node.shared.trust.lock().unwrap();
            trust.peers.insert(
                phone.clone(),
                tetherly_core::TrustedPeer {
                    device_id: phone.clone(),
                    id_pk: [84u8; 32],
                    n_pk: [84u8; 32],
                    alias: "phone".into(),
                    paired_at: 1,
                    revoked: false,
                },
            );
        }

        let req = RemoteSessionRequestFrame {
            session_id: "mirror_hb_1".into(),
            client_device_id: phone.to_string(),
            reason: RemoteSessionReason::UserInitiated,
            timestamp_ms: 1_000,
            direction: Some(RemoteSessionDirection::PushMirror),
            allow_control: Some(true),
            screen_width: Some(1080),
            screen_height: Some(2400),
            keymap_profile: None,
        };
        node.receive_remote_session_request(&phone, req).await;

        let resp_frame = phone_rx.recv().await.expect("accept resp");
        let resp = tetherly_core::RemoteSessionRespFrame::from_frame(&resp_frame).unwrap();
        assert!(resp.accepted);

        // Heartbeat task fires at 2s intervals (first tick immediate or <= 2.5s) keeping peer alive.
        let hb_frame = tokio::time::timeout(std::time::Duration::from_secs(4), phone_rx.recv())
            .await
            .expect("PushMirror heartbeat must arrive promptly")
            .expect("heartbeat frame");
        let hb = tetherly_core::InputTunnelHeartbeatFrame::from_frame(&hb_frame).unwrap();
        assert_eq!(hb.session_id, "mirror_hb_1");

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn airplay_exit_hook_clears_synthetic_session_and_resets_viewer_flags() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("airplay-exit-hook");

        // 1. Pre-armed viewer before first AU arrives still clears `screen_embedded_viewer`.
        node.shared
            .screen_embedded_viewer
            .store(true, std::sync::atomic::Ordering::Relaxed);
        node.handle_airplay_exit("rs_airplay_1", Some("uxplay crashed early".into()));
        assert!(!node
            .shared
            .screen_embedded_viewer
            .load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(
            node.shared.screen_last_error.lock().unwrap().as_deref(),
            Some("uxplay crashed early")
        );

        // 2. Active synthetic "airplay" session + buffered H.264 IDR cleared on sidecar exit.
        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_airplay_2".into(),
                peer_id: "airplay".into(),
                role: CoreRole::SessionController,
                direction: RemoteSessionDirection::PushMirror,
                allow_control: false,
                screen_width: 1179,
                screen_height: 2556,
                started_at_ms: 100,
                last_activity_ms: 100,
            },
            machine: sm,
            embedded: true,
        });
        node.shared
            .screen_embedded_viewer
            .store(true, std::sync::atomic::Ordering::Relaxed);
        node.push_external_h264_frame(1, 1179, 2556, true, 100, vec![0, 0, 0, 1, 0x65]);

        node.handle_airplay_exit("rs_airplay_2", Some("sidecar exited with 1".into()));
        assert!(node.shared.remote_session.lock().unwrap().is_none());
        assert!(!node
            .shared
            .screen_embedded_viewer
            .load(std::sync::atomic::Ordering::Relaxed));
        assert!(node.shared.screen_last_h264_idr.lock().unwrap().is_none());
        assert_eq!(
            node.shared.screen_last_error.lock().unwrap().as_deref(),
            Some("sidecar exited with 1")
        );

        let airplay_rx = node.shared.airplay.simulate_running_for_test();
        assert!(node.shared.airplay.is_running());
        node.shutdown();
        assert!(!node.shared.airplay.is_running());
        assert!(*airplay_rx.borrow());
        let _ = std::fs::remove_dir_all(dir);
    }
}
