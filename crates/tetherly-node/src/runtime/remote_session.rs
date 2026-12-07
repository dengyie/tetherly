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
    CoreError, DeviceId, InputTunnelRole as CoreRole, RemoteSessionPhase, RemoteSessionReason,
    RemoteSessionRequestFrame, RemoteSessionStateMachine,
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

    pub(super) fn reset_embedded_session_flags(&self) {
        self.shared
            .screen_embedded_viewer
            .store(false, std::sync::atomic::Ordering::Relaxed);
        *self.shared.remote_session_preset.lock().expect("rs_preset") = None;
        *self.shared.screen_last_frame.lock().expect("last_frame") = None;
        self.shared
            .screen_last_rx_codec_tag
            .store(0, std::sync::atomic::Ordering::Relaxed);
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
                    screen_width: 0,
                    screen_height: 0,
                    started_at_ms: now_ms,
                    last_activity_ms: now_ms,
                },
                machine: sm,
                embedded: embedded_viewer,
            });
            start_guard.session_id = Some(session_id.clone());
        }

        // 1. Channel isolation / polite takeover:
        //    - Legacy non-embedded full-grab sessions take over the single
        //      roaming channel and release any existing Controller tunnel.
        //    - Embedded WebView sessions use a dedicated `RemoteSessionInputChannel`
        //      and NEVER touch physical roaming with other neighbors; only if a
        //      roaming tunnel or bare 45719 channel points to the SAME target peer
        //      `peer_id` do we release/drop that same-peer roaming link so `45719`
        //      `input_client_task` on the host does not collide.
        if !embedded_viewer {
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
            .store(embedded_viewer, std::sync::atomic::Ordering::Relaxed);
        *self.shared.remote_session_preset.lock().expect("rs_preset") = None;
        *self.shared.screen_last_frame.lock().expect("last_frame") = None;
        self.shared
            .screen_last_rx_codec_tag
            .store(0, std::sync::atomic::Ordering::Relaxed);
        if embedded_viewer {
            let want_playout = if preset.is_some_and(|p| p.trim().eq_ignore_ascii_case("sharp")) {
                tetherly_core::ScreenPlayoutMode::Adaptive
            } else {
                tetherly_core::ScreenPlayoutMode::ZeroLatency
            };
            self.screen_set_playout_mode(want_playout);
        }

        // 2. Signaling (`remote_session` already reserved above before `.await`).
        let req = RemoteSessionRequestFrame {
            session_id: session_id.clone(),
            client_device_id: my_id,
            reason,
            timestamp_ms: now_ms,
        };
        let req_frame: InnerFrame = match req.to_frame() {
            Ok(f) => f,
            Err(e) => {
                *self.shared.remote_session.lock().expect("remote_session") = None;
                self.reset_embedded_session_flags();
                return Err(e);
            }
        };
        if let Err(e) = self.send_to(&peer_id, req_frame).await {
            *self.shared.remote_session.lock().expect("remote_session") = None;
            self.reset_embedded_session_flags();
            if embedded_viewer {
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

        // 3 & 4. Two-stage startup for embedded sessions vs legacy full-grab:
        //    - Legacy (`embedded_viewer == false`) opens the roaming 45719 channel
        //      and waits for `receive_remote_session_resp` to drive `enter_session`
        //      and `Controlling`.
        //    - Embedded (`embedded_viewer == true`) waits for the host's accept
        //      (`Streaming`) BEFORE dialing the dedicated `RemoteSessionInputChannel`
        //      on 45719, avoiding leaked 45719 tasks on fast rejects and avoiding
        //      sending `Enter` before the channel is open.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let resp_state = if embedded_viewer {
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
        {
            // Only reuse a channel this machine holds as the VIEWER for this
            // exact peer. `screen_peer` is also written by the server-side
            // attach (someone watching us), and `send_screen_control` falls
            // back to the server channel when `screen_ctl` is missing — a
            // role-blind check here would send the session's Start into the
            // peer's viewer pump, where it is ignored, and the start would
            // silently time out into a black screen.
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
        *self.shared.screen_last_frame.lock().expect("last_frame") = None;
        self.shared
            .screen_last_rx_codec_tag
            .store(0, std::sync::atomic::Ordering::Relaxed);
        if embedded_viewer {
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

        let viewer_pid = if embedded_viewer {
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
        let peer_id = DeviceId::parse(&state.peer_id).ok();
        *self.shared.remote_session.lock().expect("remote_session") = None;
        *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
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

    /// Inject viewer-originated pointer/wheel/key events directly into an
    /// active `SessionController` channel without arming local OS hooks.
    pub fn remote_session_inject_input(
        &self,
        events: &[tetherly_api::RemoteInputItem],
    ) -> Result<u32, CoreError> {
        let (session_id, embedded) = {
            let guard = self.shared.remote_session.lock().expect("remote_session");
            match guard.as_ref() {
                Some(s) if s.state.role == CoreRole::SessionController => {
                    (s.state.session_id.clone(), s.embedded)
                }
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
        if events.is_empty() {
            return Ok(0);
        }
        if events.len() > tetherly_core::input::INPUT_BATCH_MAX {
            return Err(CoreError::InvalidPayload(format!(
                "input batch exceeds maximum {} items",
                tetherly_core::input::INPUT_BATCH_MAX
            )));
        }

        let count = if embedded {
            self.send_remote_session_input_items(events)?
        } else {
            let wire_events = {
                let mut engine = self.shared.input_engine.lock().expect("engine");
                let mut out = Vec::with_capacity(events.len() + 2);
                for item in events {
                    match *item {
                        tetherly_api::RemoteInputItem::Move { x, y } => {
                            let cx = x.clamp(0, tetherly_core::SCREEN_UNITS);
                            let cy = y.clamp(0, tetherly_core::SCREEN_UNITS);
                            engine.set_remote_position(cx, cy);
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent::move_to(seq, cx, cy));
                        }
                        tetherly_api::RemoteInputItem::Button { mask, down } => {
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent::button(seq, mask, down));
                        }
                        tetherly_api::RemoteInputItem::Wheel { dx, dy } => {
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent::wheel(
                                seq,
                                dx.clamp(-20, 20),
                                dy.clamp(-20, 20),
                            ));
                        }
                        tetherly_api::RemoteInputItem::Key { code, down, mods } => {
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            out.push(tetherly_core::InputEvent::key(
                                seq,
                                code,
                                down,
                                mods.unwrap_or(0),
                            ));
                        }
                        tetherly_api::RemoteInputItem::ReleaseAll => {
                            engine.refresh_remote_session();
                            out.extend(engine.drain());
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
            .map(|f| (Some(f.rect.w as u32), Some(f.rect.h as u32)))
            .unwrap_or((None, None));
        let rep = self.remote_session_report();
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
            screen_width: rep.screen_width.or(frame_w),
            screen_height: rep.screen_height.or(frame_h),
            viewer_pid: rep.viewer_pid,
            preset,
            codec,
            rtt_ms,
            rx_frames: rx_stats.received,
            rx_bytes: rx_stats.bytes,
            stream_error: self
                .shared
                .screen_last_error
                .lock()
                .ok()
                .and_then(|g| g.clone()),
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
    fn spawn_session_heartbeat(&self, session_id: &str) {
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
}
