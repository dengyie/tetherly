// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime `session` handlers split from `runtime/input.rs`.

use super::*;

impl Node {
    /// Target side: enter Session mode. A single permanent Enter puts the
    /// client in focus and parks the cursor at the host screen center; the
    /// controller's first Move frame re-places it inside the session window.
    /// Nothing here touches edge state — Session mode has no boundaries.
    pub fn enter_session(&self) {
        let embedded = self.is_embedded_remote_session();
        let events = {
            let mut engine = self.shared.input_engine.lock().expect("engine");
            engine.clear_stale_remote();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            // Session mode = permanent Enter at screen center. push() assigns
            // the next seq; the client dedups by seq as with any other Enter.
            engine.force_remote_center();
            engine.drain()
        };
        // The resume/grace machinery exists for edge roaming recovery; a
        // session Enter goes straight through the live channel or fails.
        if let Err(e) = self.send_input_events(events, "remote_session_enter") {
            warn!(%e, "remote session: failed to send Enter frames");
        }
        {
            let mut sink = self.shared.input_sink.lock().expect("sink");
            let (w, h) = crate::platform::screen_size();
            sink.cursor = (w / 2, h / 2);
        }
        if embedded {
            // Embedded UI remote desktop never traps the local physical cursor
            // or arms the global keyboard swallow hook; only viewer window events
            // drive the session.
            self.disarm_input_capture();
        } else {
            *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Remote);
        }
        self.emit(UiEvent::input_seat_changed("remote", !embedded, None));
    }

    /// Target side: leave Session mode. Aborts the peer's inbound
    /// `input_client_task` (triggering `InputClient::drop` -> `release_all_inputs`),
    /// clears `input_sink` fallback held state, and restores `Local` seat
    /// without touching outbound `input_engine`/`input_out`.
    pub fn exit_session_for_peer(&self, peer: Option<&DeviceId>) {
        {
            let mut tasks = self
                .shared
                .input_client_task
                .lock()
                .expect("input_client_task");
            if let Some(p) = peer {
                if let Some((_, task)) = tasks.remove(p) {
                    task.abort();
                }
            } else {
                for (_, (_, task)) in tasks.drain() {
                    task.abort();
                }
            }
        }
        {
            let mut sink = self.shared.input_sink.lock().expect("sink");
            sink.buttons = 0;
            sink.keys_down.clear();
        }
        if peer.is_none() || self.shared.input_peer.lock().expect("input_peer").as_ref() == peer {
            *self.shared.input_peer.lock().expect("input_peer") = None;
            *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
        }
        self.emit(UiEvent::input_seat_changed("local", false, None));
    }

    pub fn exit_session(&self) {
        self.exit_session_for_peer(None);
    }

    /// Host side of an ADR-138 session request. Validate-first: a malformed
    /// session_id is rejected outright, never aliased into a sentinel that
    /// would keep flowing through policy checks.
    pub async fn receive_remote_session_request(
        &self,
        peer: &DeviceId,
        mut frame: RemoteSessionRequestFrame,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_alias(peer).unwrap_or_else(|| peer_str.clone());

        frame.sanitize();
        if InputTunnelValidator::validate_session_id(&frame.session_id).is_err() {
            warn!(peer = %peer, "invalid remote session_id rejected");
            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Warning,
                "remote_session_rejected",
                Some(peer_str.clone()),
                "Rejected remote session request: invalid session_id".to_string(),
                false,
            );
            return;
        }

        // Single-session invariant: Busy while this node is already hosting
        // (or negotiating) a remote session, regardless of requester.
        let policy = self.input_policy();
        let profile = self.peer_profile(peer);

        let (accept, reject_reason) = {
            let guard = self.shared.remote_session.lock().expect("remote_session");
            if guard.is_some() {
                (false, Some(RemoteSessionRejectReason::Busy))
            } else if !policy.enabled
                || !policy.allow_inbound_control
                || !policy.is_peer_eligible(&profile)
            {
                (false, Some(RemoteSessionRejectReason::PolicyDisabled))
            } else if !matches!(
                self.screen_state(),
                ScreenState::Allowed | ScreenState::Streaming
            ) {
                // ADR-138 §2.4: a host that never allowed screen streaming
                // auto-allows for the session — the user explicitly chose to
                // be controlled via the session handshake. Policy gating
                // happened above. `Requested` (a 45720 dial that raced this
                // handler) counts as never-allowed; `Idle/Requested` →
                // allow. An explicit prior `Allowed`/`Streaming` is kept.
                // `allow()` only transitions from `Requested|Allowed`, so
                // mark the imminent 45720 dial first (idempotent with the
                // real dial's on_peer_connected) — from Idle the allow
                // would be a silent no-op and the later Start would be
                // refused at Requested (trace: refused=1, state wedged at
                // Requested, screen never streams).
                self.shared
                    .screen_engine
                    .lock()
                    .expect("screen")
                    .on_peer_connected();
                self.screen_allow();
                // Mark the consent as session-scoped so teardown revokes it;
                // an operator's pre-existing Allowed|Streaming must survive.
                self.shared
                    .remote_session_auto_allowed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                (true, None)
            } else {
                (true, None)
            }
        };

        if !accept {
            if let Some(reason) = reject_reason {
                let resp = RemoteSessionRespFrame {
                    session_id: frame.session_id.clone(),
                    accepted: false,
                    reject_reason: Some(reason.as_str().to_string()),
                    screen_width: 0,
                    screen_height: 0,
                    keymap_profile: None,
                    timestamp_ms: now_ms,
                };
                if let Ok(inner) = resp.to_frame() {
                    let _ = self.send_to(peer, inner).await;
                }
                self.record_audit(
                    AuditCategory::Security,
                    AuditSeverity::Warning,
                    "remote_session_rejected",
                    Some(peer_str.clone()),
                    format!(
                        "Rejected remote session request from {}: {}",
                        peer_str,
                        reason.as_str()
                    ),
                    false,
                );
            }
            return;
        }

        // Ensure we are not simultaneously acting as a roaming controller before
        // accepting inbound remote-session control.
        if self.active_tunnel_role() == Some(InputTunnelRole::Controller)
            || self.input_engine_seat() == CursorSeat::Remote
        {
            let _ = self.input_stop().await;
        }

        // Accept: register as SessionTarget, then answer with this machine's
        // physical resolution and suggested keymap preset.
        let (width, height) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            (layout.display.width, layout.display.height)
        };
        let state = ActiveRemoteSessionState {
            session_id: frame.session_id.clone(),
            peer_id: peer_str.clone(),
            role: InputTunnelRole::SessionTarget,
            screen_width: width,
            screen_height: height,
            started_at_ms: now_ms,
            last_activity_ms: now_ms,
        };
        let mut sm = RemoteSessionStateMachine::new();
        let _ = sm.request_received();
        let _ = sm.accepted();
        *self.shared.remote_session.lock().expect("remote_session") = Some(RemoteSessionState {
            state: state.clone(),
            machine: sm,
        });

        // Screen flow gate: consent is already open (or auto-allowed above);
        // the controller drives Start via the existing screen control path.
        let resp = RemoteSessionRespFrame {
            session_id: frame.session_id.clone(),
            accepted: true,
            reject_reason: None,
            screen_width: width,
            screen_height: height,
            keymap_profile: policy.keymap.clone(),
            timestamp_ms: now_ms,
        };
        if let Ok(inner) = resp.to_frame() {
            let _ = self.send_to(peer, inner).await;
        }

        self.emit(UiEvent::input_tunnel_session_started(
            &frame.session_id,
            &peer_str,
            &alias,
            "session_target",
            Some(width),
            Some(height),
            now_ms,
        ));
        self.record_audit(
            AuditCategory::Security,
            AuditSeverity::Notice,
            "remote_session_started",
            Some(peer_str.clone()),
            format!(
                "Remote desktop session {} accepted from peer {} (target role)",
                frame.session_id, peer_str
            ),
            true,
        );
    }

    /// Controller side: process the host's session answer. On accept, store
    /// the viewport baseline and enter Session mode (Enter frame out).
    pub async fn receive_remote_session_resp(
        &self,
        peer: &DeviceId,
        mut frame: RemoteSessionRespFrame,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();

        frame.sanitize();
        if InputTunnelValidator::validate_session_id(&frame.session_id).is_err() {
            warn!(peer = %peer, "invalid remote session_id in resp");
            return;
        }

        let current = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .clone();
        let Some(state) = current else {
            return; // No session in flight; a late resp must not resurrect it.
        };
        if state.session_id != frame.session_id || state.peer_id != peer_str {
            return; // Stale or foreign resp.
        }
        if !frame.accepted {
            let reason = frame
                .reject_reason
                .as_deref()
                .and_then(RemoteSessionRejectReason::from_reason)
                .map(|r| r.as_str().to_string())
                .unwrap_or_else(|| "unspecified".to_string());
            *self.shared.remote_session.lock().expect("remote_session") = None;
            *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
            self.reset_embedded_session_flags();
            // Controller-side reject: if a *previous* session on this node had
            // left the auto-allow latch set (crash race), clear it — the
            // reject path itself never granted consent.
            self.shared
                .remote_session_auto_allowed
                .store(false, std::sync::atomic::Ordering::Relaxed);
            self.emit(UiEvent::input_tunnel_session_closed(
                &frame.session_id,
                &peer_str,
                self.peer_alias(peer).unwrap_or_else(|| peer_str.clone()),
                &reason,
                now_ms,
            ));
            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Info,
                "remote_session_rejected",
                Some(peer_str.clone()),
                format!("Remote session rejected by host: {reason}"),
                false,
            );
            return;
        }

        let mut sm = state.machine;
        // Viewer-side transitions: Requesting --accepted()--> Streaming
        // (session established, Enter outgoing) --input_enabled()-->
        // Controlling (Enter sent through 45719, Session mode active). The
        // wire's `accepted` flag drives BOTH hops: without the second hop the
        // viewer machine never reaches Controlling and every start times out.
        if sm.accepted().is_err() {
            return; // Duplicate resp or concurrent teardown.
        }
        {
            let mut guard = self.shared.remote_session.lock().expect("remote_session");
            if let Some(s) = guard.as_mut() {
                s.machine = sm;
                s.state.screen_width = frame.screen_width.max(1);
                s.state.screen_height = frame.screen_height.max(1);
                s.state.last_activity_ms = now_ms;
            }
        }
        // Session-scoped keymap: the host's suggested preset drives how this
        // controller's keystrokes are remapped for the lifetime of the
        // session (cleared on close). The operator's own policy stays intact.
        if let Some(profile) = frame.keymap_profile.as_deref() {
            if tetherly_core::KeyMapProfile::from_preset(profile).is_some() {
                *self.shared.remote_session_keymap.lock().expect("rs_keymap") =
                    Some(profile.to_string());
            }
        }
        self.enter_session();
        {
            let mut guard = self.shared.remote_session.lock().expect("remote_session");
            if let Some(s) = guard.as_mut() {
                // enter_session sent the Enter frames — the session is now
                // controlling. A concurrent close may have cleared the slot;
                // that close wins and the transition is dropped.
                let _ = s.machine.input_enabled();
            }
        }
        self.record_audit(
            AuditCategory::Security,
            AuditSeverity::Notice,
            "remote_session_controlling",
            Some(peer_str.clone()),
            format!("Remote session {} entered Controlling", frame.session_id),
            true,
        );
    }

    /// Either side: gracefully end the session. Flushes held inputs on the
    /// target via `exit_session` and clears the slot; idempotent.
    pub async fn receive_remote_session_close(
        &self,
        peer: &DeviceId,
        frame: RemoteSessionCloseFrame,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let current = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .clone();
        let Some(state) = current else {
            return;
        };
        // §187: only the session's OWN peer may close it. The OR let any peer
        // match one arm alone — with `rs_<now_ms>` guessable, a third
        // authenticated peer forging a Close with the live id could tear down
        // someone else's session. Peer match keeps the half-open teardown
        // semantic (its own peer may close even with a stale id).
        if state.peer_id != peer_str {
            return;
        }
        *self.shared.remote_session.lock().expect("remote_session") = None;
        *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
        *self.shared.remote_session_preset.lock().expect("rs_preset") = None;
        self.shared
            .remote_session_embedded
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .screen_embedded_viewer
            .store(false, std::sync::atomic::Ordering::Relaxed);
        // Session-scoped screen consent: the accept path may have auto-allowed
        // streaming — pull it back so the peer cannot re-dial 45720 after the
        // session without a fresh grant. An operator allow granted before the
        // session is left untouched. The 45720 channel survives the Close
        // (remote_session_start reuses it across sessions), so the revocation
        // must NOT use `on_peer_gone`: that resets `next_seq` to 1 while the
        // still-attached receiver keeps `last_seq`, and leaves the engine in
        // Idle where `allow()` is a no-op and every later Start is refused.
        // `revoke()` lands in `Requested` and keeps the sequence monotonic;
        // genuine channel death is still reset by the gen-guarded loop-exit
        // `on_peer_gone`.
        if self
            .shared
            .remote_session_auto_allowed
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            self.shared.screen_engine.lock().expect("screen").revoke();
            let state = self.screen_state();
            let allowed = matches!(state, ScreenState::Allowed | ScreenState::Streaming);
            // The channel typically survives the session — report the real
            // peer so the UI does not show a viewer-less state while the
            // 45720 connection is still open.
            let peer = self
                .shared
                .screen_peer
                .lock()
                .expect("screen_peer")
                .as_ref()
                .map(|p| p.to_string());
            self.emit(UiEvent::screen_state_changed(state.as_str(), allowed, peer));
        }
        if state.role.is_receiving() {
            self.exit_session_for_peer(Some(peer));
        } else {
            // Controller side: drop both the screen and input channels with the session.
            self.screen_stop().await.ok();
            self.input_stop().await.ok();
        }
        let alias = self.peer_alias(peer).unwrap_or_else(|| peer_str.clone());
        self.emit(UiEvent::input_tunnel_session_closed(
            &state.session_id,
            &state.peer_id,
            &alias,
            InputTunnelValidator::sanitize_reason(&frame.reason),
            now_ms,
        ));
        self.record_audit(
            AuditCategory::Security,
            AuditSeverity::Notice,
            "remote_session_closed",
            Some(state.peer_id.clone()),
            format!(
                "Remote session {} closed: {}",
                state.session_id,
                InputTunnelValidator::sanitize_reason(&frame.reason)
            ),
            true,
        );
    }

    /// Refresh session liveness. Called by the controller's heartbeat loop.
    pub fn touch_remote_session(&self, session_id: &str) {
        let now_ms = self.shared.clock.unix_ms();
        let mut guard = self.shared.remote_session.lock().expect("remote_session");
        if let Some(s) = guard.as_mut() {
            if s.session_id == session_id {
                s.state.last_activity_ms = now_ms;
            }
        }
    }

    /// Idle-timeout sweep, mirrors `input_tunnel_status` semantics. Returns
    /// `true` when a session was force-closed.
    pub fn remote_session_idle_check(&self) -> bool {
        let now_ms = self.shared.clock.unix_ms();
        let policy = self.input_policy();
        let expired = {
            let guard = self.shared.remote_session.lock().expect("remote_session");
            match guard.as_ref() {
                Some(s) => {
                    policy.idle_timeout_secs != 0
                        && now_ms.saturating_sub(s.last_activity_ms)
                            > (policy.idle_timeout_secs as u64) * 1000
                }
                None => false,
            }
        };
        if !expired {
            return false;
        }
        let state = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .clone();
        if let Some(s) = state {
            let peer = DeviceId::parse(&s.peer_id).ok();
            *self.shared.remote_session.lock().expect("remote_session") = None;
            *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
            *self.shared.remote_session_preset.lock().expect("rs_preset") = None;
            self.shared
                .remote_session_embedded
                .store(false, std::sync::atomic::Ordering::Relaxed);
            self.shared
                .screen_embedded_viewer
                .store(false, std::sync::atomic::Ordering::Relaxed);
            if self
                .shared
                .remote_session_auto_allowed
                .swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                // Same rationale as the Close handler: the 45720 channel
                // survives the session, so revoke to `Requested` (keep seq
                // monotonic) instead of the channel-death `on_peer_gone`.
                self.shared.screen_engine.lock().expect("screen").revoke();
                let state = self.screen_state();
                let allowed = matches!(state, ScreenState::Allowed | ScreenState::Streaming);
                let live_peer = self
                    .shared
                    .screen_peer
                    .lock()
                    .expect("screen_peer")
                    .as_ref()
                    .map(|p| p.to_string());
                self.emit(UiEvent::screen_state_changed(
                    state.as_str(),
                    allowed,
                    live_peer,
                ));
            }
            if s.role.is_receiving() {
                self.exit_session_for_peer(peer.as_ref());
            } else {
                let node = self.clone_handle();
                tokio::spawn(async move {
                    let _ = node.screen_stop().await;
                    let _ = node.input_stop().await;
                });
            }
            if let Some(peer) = peer {
                let close = RemoteSessionCloseFrame {
                    session_id: s.session_id.clone(),
                    reason: "idle timeout exceeded".to_string(),
                    timestamp_ms: now_ms,
                };
                if let Ok(inner) = close.to_frame() {
                    let node = self.clone_handle();
                    tokio::spawn(async move {
                        let _ = node.send_to(&peer, inner).await;
                    });
                }
            }
            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Notice,
                "remote_session_idle_timeout",
                Some(s.peer_id.clone()),
                format!("Remote session {} closed due to idle timeout", s.session_id),
                true,
            );
            return true;
        }
        false
    }

    /// Current remote session snapshot for status/REST consumers.
    pub fn remote_session_status(&self) -> Option<ActiveRemoteSessionState> {
        self.shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_ref()
            .map(|s| s.state.clone())
    }

    /// ADR-138: is a remote desktop session active on this node (either side)?
    /// While true, roaming takeover is suppressed and the watcher must not
    /// auto-attach — the session owns the single outbound input channel.
    pub fn remote_session_active(&self) -> bool {
        self.shared
            .remote_session
            .lock()
            .expect("remote_session")
            .is_some()
    }

    /// Physical movement a mouse must accumulate (px, Manhattan over
    /// coordinate deltas) after its last idle gap before an edge-push may
    /// take over. ~1/4 of a 1080p screen height: real use from anywhere on
    /// the screen crosses it, plug-in jitter (a few px) never does.
    pub(super) const REVERSE_ARM_MIN_PX: i64 = 300;
    /// v0.2.41 local-hand ownership: physical travel (px, same accumulator)
    /// after which a hand that also moved the cursor out of the trigger zone
    /// owns the cursor even though the controller's Enter parked it here.
    /// Far above a desk bump (a few px), well below a deliberate reach for
    /// the shared edge (production sweeps: 64-200 px).
    pub(super) const REVERSE_HAND_OWNS_PX: i64 = 64;
    /// Idle gap that resets the movement accumulator (and absorbs the
    /// plug-in/unplug position jump).
    pub(super) const REVERSE_RESET_AFTER_MS: u64 = 2000;
    /// Dwell required when the distance gate IS armed (real traversal
    /// happened): the topology `delay_ms` floor, ~100ms.
    pub(super) const REVERSE_DWELL_ARMED_MS: u64 = 100;
    /// Dwell required when the distance gate is NOT armed. Production
    /// 2026-11-12 (v0.2.23): the entry placement parks the cursor ON the
    /// shared edge, so the most natural reverse gesture — push down from
    /// where the cursor already sits — accumulates near-zero coordinate
    /// travel (the OS clamps at height-1, dy collapses) and the 300px gate
    /// never armed: every push died in the blocked branch with accum_px≈0,
    /// silently. Instead of a hard veto there, an un-armed push must now
    /// dwell CONTIGUOUSLY (gaps <= TOUCH_GAP_MS) for this long to fire. A
    /// real hand holds the push far longer; plug-in jitter / desk bumps are
    /// isolated spikes that reset the dwell long before 600ms.
    pub(super) const REVERSE_DWELL_UNARMED_MS: u64 = 600;
    /// Cooldown between automatic flips while the controller's cursor may
    /// be parked on this screen (storm fence).
    pub(super) const REVERSE_COOLDOWN_MS: u128 = 3000;
    /// v0.2.33: cooldown when the local user owns the cursor — only an
    /// anti-spam fence for the in-flight attach, so a quick back-and-forth
    /// is not swallowed for 3 s.
    pub(super) const REVERSE_COOLDOWN_LOCAL_OWNER_MS: u128 = 1000;
}
