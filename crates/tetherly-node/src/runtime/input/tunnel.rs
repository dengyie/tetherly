// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime `tunnel` handlers split from `runtime/input.rs`.

use super::*;

static INPUT_TUNNEL_SID_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn next_tunnel_session_id(now_ms: u64) -> String {
    let seq = INPUT_TUNNEL_SID_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("tun_{now_ms}_{seq}")
}

impl Node {
    /// Ingest and process an inbound InputTunnelRequestFrame from a controller peer.
    pub async fn receive_input_tunnel_request(
        &self,
        peer: &DeviceId,
        mut frame: InputTunnelRequestFrame,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_display_name(peer);

        frame.sanitize();
        if InputTunnelValidator::validate_session_id(&frame.session_id).is_err() {
            warn!(peer = %peer, session_id = %frame.session_id, "invalid input tunnel session_id rejected");
            return;
        }

        let policy = self.input_policy();
        let profile = self.peer_profile(peer);

        let rejection_reason = if !policy.enabled {
            Some("virtual peripheral sharing disabled".to_string())
        } else if !policy.allow_inbound_control {
            Some("inbound input control rejected by target policy".to_string())
        } else if self.is_input_inbound_blocked() {
            Some("peer locked to local screen".to_string())
        } else if !policy.is_peer_eligible(&profile) {
            Some("peer ineligible under input policy filters".to_string())
        } else if self.remote_session_locks_local_roaming() {
            // ADR-138 §2.7 single-session invariant, inbound half: a non-embedded
            // remote desktop session (or host SessionTarget) owns the seat, so a
            // roaming tunnel request must not stack a second controller. Embedded
            // viewer sessions are decoupled and allow inbound roaming freely.
            Some("remote desktop session active".to_string())
        } else if self.embedded_remote_session_peer().as_deref() == Some(peer_str.as_str()) {
            Some("embedded remote desktop session active with peer".to_string())
        } else {
            None
        };

        if let Some(reason) = rejection_reason {
            let resp = InputTunnelRespFrame {
                session_id: frame.session_id.clone(),
                accepted: false,
                reject_reason: Some(reason.clone()),
                capture_width: None,
                capture_height: None,
                timestamp_ms: now_ms,
            };
            if let Ok(inner) = resp.to_frame() {
                let _ = self.send_to(peer, inner).await;
            }
            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Warning,
                "input_tunnel_rejected",
                Some(peer_str.clone()),
                format!(
                    "Rejected inbound input tunnel request from {}: {}",
                    peer_str, reason
                ),
                false,
            );
            return;
        }

        // Polite takeover: if this node is currently the CONTROLLER of another
        // input tunnel, the incoming request hands control over to the peer.
        // Demote ourselves first — otherwise both machines keep an open
        // outbound channel and both cursors are driven simultaneously (two
        // controllers fighting), which is unreachable-to-debug drift and is
        // exactly what broke reverse (Windows -> Mac) control.
        //
        // NOTE (production 2026-11-12): a same-peer request here is
        // ambiguous — the peer watcher's stale redial (which must NOT demote
        // a live roaming session) and the peer user's explicit reverse
        // takeover (which must) are wire-identical. The demotion stays, and
        // the fix lives on the requesting side: the watcher debounces a
        // pending (<10s) Controller session instead of re-arming every tick
        // (cmd_core watcher loop), so a stale redial never reaches this
        // branch while the user's roaming is alive.
        if self.active_tunnel_role() == Some(InputTunnelRole::Controller) {
            info!(peer = %peer_str, "input tunnel takeover: releasing local controller session");
            let _ = self.input_stop().await;
            self.record_audit(
                AuditCategory::Config,
                AuditSeverity::Info,
                "input_tunnel_takeover_released",
                Some(peer_str.clone()),
                "Released local controller session: peer took over as controller".to_string(),
                true,
            );
        }

        let (width, height) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            (layout.display.width, layout.display.height)
        };

        let (clamped_entry_x, clamped_entry_y) = match (frame.entry_x, frame.entry_y) {
            (Some(x), Some(y)) => {
                let (cx, cy) = InputTunnelValidator::clamp_coords(x, y, width, height);
                (Some(cx), Some(cy))
            }
            (Some(x), None) => {
                let (cx, _) = InputTunnelValidator::clamp_coords(x, 0, width, height);
                (Some(cx), None)
            }
            (None, Some(y)) => {
                let (_, cy) = InputTunnelValidator::clamp_coords(0, y, width, height);
                (None, Some(cy))
            }
            (None, None) => (None, None),
        };

        // Multi-controller coexistence (3+ devices): while another peer already
        // holds an active Target pre-arm or active roam on this Target screen,
        // a background idle pre-arm (`entry_x == None && entry_y == None`) from
        // a third node's watcher must NOT hijack `active_input_tunnel`,
        // `input_peer`, or `engine.edge()` and trigger superseded ping-pong.
        // Acknowledge with screen dimensions so the idle peer's watcher stays
        // satisfied without disturbing the existing Target grant.
        let other_peer_roaming_here = clamped_entry_x.is_none()
            && clamped_entry_y.is_none()
            && self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel")
                .as_ref()
                .is_some_and(|s| s.role == InputTunnelRole::Target && s.peer_id != peer_str);
        if other_peer_roaming_here {
            let resp = InputTunnelRespFrame {
                session_id: frame.session_id,
                accepted: true,
                reject_reason: None,
                capture_width: Some(width),
                capture_height: Some(height),
                timestamp_ms: now_ms,
            };
            if let Ok(inner) = resp.to_frame() {
                let _ = self.send_to(peer, inner).await;
            }
            return;
        }

        let session = ActiveInputTunnelSession {
            session_id: frame.session_id.clone(),
            peer_id: peer_str.clone(),
            role: InputTunnelRole::Target,
            requested_edge: frame.requested_edge,
            entry_x: clamped_entry_x,
            entry_y: clamped_entry_y,
            capture_width: Some(width),
            capture_height: Some(height),
            started_at_ms: now_ms,
            last_activity_ms: now_ms,
            pre_arm_epoch: next_pre_arm_epoch(),
        };

        let superseded_target_peer = {
            let mut guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            let prev = guard.as_ref().and_then(|s| {
                if s.role == InputTunnelRole::Target && s.peer_id != peer_str {
                    Some((s.session_id.clone(), s.peer_id.clone()))
                } else {
                    None
                }
            });
            *guard = Some(session);
            prev
        };
        if let Some((prev_sid, prev_peer_str)) = superseded_target_peer {
            if let Ok(prev_id) = DeviceId::parse(&prev_peer_str) {
                let rel_frame = InputTunnelReleaseFrame {
                    session_id: prev_sid,
                    exit_edge: None,
                    return_x: None,
                    return_y: None,
                    reason: "superseded by another controller".to_string(),
                    timestamp_ms: now_ms,
                };
                if let Ok(inner) = rel_frame.to_frame() {
                    let node = self.clone_handle();
                    tokio::spawn(async move {
                        let _ = node.send_to(&prev_id, inner).await;
                    });
                }
            }
        }

        // Production 2026-11-12 (v0.2.18): the TARGET side never told the
        // engine which shared edge this session sits on. The controller side
        // resolves its edge in `input_tunnel_attach` (policy → topology →
        // Right); here nothing did, so a target that has no policy edge
        // (Windows production box) kept the engine's default Right while the
        // real pair is bottom. The user's push at the bottom edge then
        // matched no zone in `maybe_auto_reverse` / the drive normalization
        // (both read `engine.edge()`) and was silently swallowed — "Windows
        // bottom cannot reach the Mac", with zero crossing logs. Resolve the
        // same ladder on accept: the controller's requested edge INVERTED
        // (the boundary it crossed is this side's OPPOSITE edge — the mac's
        // Top crossing and windows' Bottom sit on the same physical
        // boundary), then local policy, then the topology neighbor for this
        // peer, then Right. Also seed `input_peer` so the drive path's
        // topology fallback resolves while the session lives (the channel
        // may not be dialed yet).
        //
        // Production 2026-11-12 (v0.2.22): arming the engine with the
        // controller's edge AS SENT pinned windows' shared edge to Top —
        // the controller's own side of the boundary. Every bottom-edge
        // push matched no zone (`_` arm, silent) and the reverse takeover
        // could never fire: "windows mouse never leaves windows". The
        // inversion is symmetric: the reverse takeover sends THIS side's
        // engine edge (Bottom) as requested_edge, and the mac's accept
        // inverts it back to its own Top.
        let target_edge: tetherly_core::ScreenEdge = if let Some(e) = frame.requested_edge {
            let screen_edge: tetherly_core::ScreenEdge = e.into();
            screen_edge.opposite()
        } else if let Some(e) = policy.edge.as_deref() {
            e.parse::<tetherly_core::ScreenEdge>()
                .unwrap_or(tetherly_core::ScreenEdge::Right)
        } else {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            layout
                .neighbors
                .iter()
                .find_map(|(de, n)| {
                    if n.peer_id == peer_str {
                        Some((*de).into())
                    } else {
                        None
                    }
                })
                .unwrap_or(tetherly_core::ScreenEdge::Right)
        };
        *self.shared.input_peer.lock().expect("input_peer") = Some(peer.clone());
        {
            let mut engine = self.shared.input_engine.lock().expect("engine");
            engine.set_edge(target_edge);
            let (_, _, ew, eh) = crate::platform::cached_virtual_desktop_bounds();
            engine.resize(ew.max(1), eh.max(1));
        }

        // Reset any leftover arming/dwell state from an earlier session.
        self.reset_reverse_arming_state();
        // v0.2.31: a pre-arm accept carries no entry placement — the
        // controller has not crossed, the cursor on this screen is still
        // the local user's, so there is no parked entry position for the
        // zone gate to protect. Leave the gate OPEN: production 2026-11-13
        // 22:28 the peer returned home, re-pre-armed within ms, and this
        // node's user — cursor already resting on the shared edge where
        // the peer's stint had left it — pushed into the edge for 8 s
        // against a closed gate ("dwell gated") before moving interior
        // and back. The gate closes again when the controller's Enter
        // actually arrives (`note_controller_entered`).
        if clamped_entry_x.is_none() || clamped_entry_y.is_none() {
            self.shared.reverse_zone_dirty.store(true, Ordering::SeqCst);
            self.trace_input(
                "zone_gate",
                format!("open: pre-arm accept without entry placement peer={peer_str}"),
            );
            // v0.2.33: same fact, stronger consequence — the local user
            // holds the cursor, so an edge push takes the controller-parity
            // fast path (production 13:05:07: 3.6 s first entry).
            self.shared
                .reverse_local_owner
                .store(true, Ordering::SeqCst);
            self.trace_input("reverse_owner", "local: pre-arm accept");
        }

        // Apply the controller's proportional entry placement: without this
        // the cursor on this screen stays parked wherever the previous
        // session left it (production showed a constant bottom-center start)
        // until the first Move frame happens to arrive. The entry is in this
        // display's pixel coordinates (clamped above); warp the real cursor
        // there so control begins exactly where the cross-screen mapping
        // says. SetCursorPos warps are injected events and are filtered by
        // the local capture hook, so no feedback loop.
        if let (Some(ex), Some(ey)) = (clamped_entry_x, clamped_entry_y) {
            let (sw, sh) = crate::platform::screen_size();
            let (vx, vy, vw, vh) = crate::platform::cached_virtual_desktop_bounds();
            let px = ex.clamp(0, sw.saturating_sub(1));
            let py = ey.clamp(0, sh.saturating_sub(1));
            crate::platform::warp_mouse_position(px, py);
            {
                let mut sink = self.shared.input_sink.lock().expect("sink");
                sink.cursor = (
                    Self::px_to_screen_units(px - vx, vw.max(1) as u32),
                    Self::px_to_screen_units(py - vy, vh.max(1) as u32),
                );
            }
            self.record_audit(
                AuditCategory::Config,
                AuditSeverity::Info,
                "input_tunnel_entry_applied",
                Some(peer_str.clone()),
                format!("Placed cursor at controller-mapped entry ({px}, {py})"),
                true,
            );
        }

        let resp = InputTunnelRespFrame {
            session_id: frame.session_id.clone(),
            accepted: true,
            reject_reason: None,
            capture_width: Some(width),
            capture_height: Some(height),
            timestamp_ms: now_ms,
        };

        if let Ok(inner) = resp.to_frame() {
            let _ = self.send_to(peer, inner).await;
        }

        self.emit(UiEvent::input_tunnel_session_started(
            &frame.session_id,
            &peer_str,
            &alias,
            "target",
            Some(width),
            Some(height),
            now_ms,
        ));

        self.record_audit(
            AuditCategory::Security,
            AuditSeverity::Notice,
            "input_tunnel_started",
            Some(peer_str.clone()),
            format!(
                "Inbound input tunnel established with peer {} (target role)",
                peer_str
            ),
            true,
        );
    }

    /// Ingest and process an inbound InputTunnelRespFrame from a target peer.
    pub async fn receive_input_tunnel_resp(
        &self,
        peer: &DeviceId,
        mut frame: InputTunnelRespFrame,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_display_name(peer);

        frame.sanitize();
        if InputTunnelValidator::validate_session_id(&frame.session_id).is_err() {
            return;
        }

        // `input_tunnel_attach` pre-arms the controller session before the
        // request is answered, so a resp that matches no live session is
        // stale: the tunnel was released or timed out while the answer was in
        // flight. Release is terminal — a late resp must not resurrect the
        // tunnel or hijack the seat.
        {
            let mut guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            let Some(session) = guard.as_mut() else {
                tracing::info!(session_id = %frame.session_id, peer = %peer_str, "input tunnel resp: no armed session; dropping stale resp");
                return;
            };
            if session.session_id != frame.session_id || session.peer_id != peer_str {
                tracing::info!(session_id = %frame.session_id, armed = %session.session_id, peer = %peer_str, "input tunnel resp: session/peer mismatch; dropping stale resp");
                return;
            }
            if frame.accepted {
                session.capture_width = frame.capture_width;
                session.capture_height = frame.capture_height;
                session.last_activity_ms = now_ms;
            } else {
                *guard = None;
            }
        }

        if frame.accepted {
            info!(
                session_id = %frame.session_id,
                peer = %peer_str,
                "input tunnel resp: accepted"
            );
            // §102.7 (m3_12 windows red): the takeover chain starts here —
            // capture the ACCEPTED resp in the decision ring so a red run
            // shows whether the pump died before or after this point.
            self.trace_input("takeover", format!("resp ACCEPTED peer={peer_str}"));
            // v0.2.32: the accept carries the target's screen size; hand it
            // to the engine so remote deltas normalize against the PEER
            // screen (1 local px = 1 remote px at 100 %) instead of the
            // local one (0.77/0.89 pt per px and anisotropic on a 1920x1080
            // controller driving a 1470x956 Mac, production 2026-11-13).
            let remote_screen = match (frame.capture_width, frame.capture_height) {
                (Some(w), Some(h)) if w > 0 && h > 0 => {
                    Some((w.min(i32::MAX as u32) as i32, h.min(i32::MAX as u32) as i32))
                }
                _ => None,
            };
            self.shared
                .input_engine
                .lock()
                .expect("engine")
                .set_remote_screen(remote_screen);
            self.trace_input(
                "remote_screen",
                match remote_screen {
                    Some((w, h)) => format!("peer={peer_str} {w}x{h}"),
                    None => format!("peer={peer_str} unknown (local-size fallback)"),
                },
            );
            let _ = self.ensure_input_capture();
            if !self.input_channel_open().await {
                if let Err(e) = self.open_input(peer).await {
                    warn!(%peer, %e, "input channel open during tunnel accept response failed");
                }
            }

            // A tunnel handshake establishes network connectivity, NOT cursor boundary crossing.
            // Preserve Remote seat if we are already mid-roam (e.g. multi-hop attach).
            if self.input_engine_seat() == CursorSeat::Remote {
                *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Remote);
                self.emit(UiEvent::input_seat_changed(
                    "remote",
                    true,
                    Some(peer_str.clone()),
                ));
            } else {
                *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
                self.emit(UiEvent::input_seat_changed(
                    "local",
                    true,
                    Some(peer_str.clone()),
                ));
            }

            self.emit(UiEvent::input_tunnel_session_started(
                &frame.session_id,
                &peer_str,
                &alias,
                "controller",
                frame.capture_width,
                frame.capture_height,
                now_ms,
            ));

            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Notice,
                "input_tunnel_started",
                Some(peer_str.clone()),
                format!(
                    "Outbound input tunnel accepted by peer {} (controller role)",
                    peer_str
                ),
                true,
            );
        } else {
            let reason = frame
                .reject_reason
                .unwrap_or_else(|| "rejected by peer".to_string());
            *self
                .shared
                .input_reconnect_deadline
                .lock()
                .expect("deadline") = None;
            self.shared
                .input_buffered_frames
                .lock()
                .expect("buffered")
                .clear();
            if self.input_engine_seat() == CursorSeat::Remote {
                self.rescue_seat_to_local(false);
            } else {
                *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
                self.emit(UiEvent::input_seat_changed(
                    "local",
                    false,
                    Some(peer_str.clone()),
                ));
            }

            self.emit(UiEvent::input_tunnel_session_closed(
                &frame.session_id,
                &peer_str,
                &alias,
                &reason,
                now_ms,
            ));

            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Warning,
                "input_tunnel_rejected",
                Some(peer_str.clone()),
                format!(
                    "Input tunnel request rejected by peer {}: {}",
                    peer_str, reason
                ),
                false,
            );
        }
    }

    /// Ingest and process an inbound InputTunnelReleaseFrame from either end of the tunnel.
    pub async fn receive_input_tunnel_release(
        &self,
        peer: &DeviceId,
        mut frame: InputTunnelReleaseFrame,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_alias(peer).unwrap_or_else(|| peer_str.clone());

        frame.sanitize();
        let (was_active, released_role) = {
            let mut guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            // Match BEFORE taking: a stale/foreign release (other peer,
            // other session) must leave the live grant untouched.
            let matches = guard.as_ref().is_some_and(|session| {
                session.peer_id == peer_str
                    && (frame.session_id.is_empty() || session.session_id == frame.session_id)
            });
            let role = if matches {
                guard.take().map(|s| s.role)
            } else {
                if guard.is_some() {
                    tracing::info!(
                        peer = %peer_str,
                        session_id = %frame.session_id,
                        "ignoring input tunnel release for a session that is not ours"
                    );
                }
                None
            };
            (matches, role)
        };

        if was_active {
            if released_role == Some(InputTunnelRole::Controller)
                && self.input_engine_seat() == CursorSeat::Remote
            {
                self.rescue_seat_to_local(false);
            } else {
                *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
                self.emit(UiEvent::input_seat_changed(
                    "local",
                    false,
                    Some(peer_str.clone()),
                ));
            }

            self.emit(UiEvent::input_tunnel_session_closed(
                &frame.session_id,
                &peer_str,
                &alias,
                &frame.reason,
                now_ms,
            ));

            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Info,
                "input_tunnel_closed",
                Some(peer_str.clone()),
                format!(
                    "Input tunnel released by peer {}: {}",
                    peer_str, frame.reason
                ),
                true,
            );
        }
    }

    /// Ingest and process keepalive heartbeat for an active input tunnel.
    pub fn receive_input_tunnel_heartbeat(
        &self,
        peer: &DeviceId,
        frame: InputTunnelHeartbeatFrame,
    ) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();

        let mut guard = self
            .shared
            .active_input_tunnel
            .lock()
            .expect("active_input_tunnel");
        if let Some(ref mut session) = *guard {
            if session.session_id == frame.session_id && session.peer_id == peer_str {
                session.last_activity_ms = now_ms;
            }
        }
        // ADR-138: the controller's session heartbeat also keeps the *session*
        // slot alive on the host. Without this the host-side
        // `remote_session.last_activity_ms` is written only once at accept and
        // the idle sweep force-closes every session after `idle_timeout_secs`
        // even while the operator is actively typing.
        if let Some(s) = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_mut()
        {
            if s.state.session_id == frame.session_id && s.state.peer_id == peer_str {
                s.state.last_activity_ms = now_ms;
            }
        }
    }

    /// The 45719 receive pump calls this for every inbound input frame:
    /// frames flowing on the tunnel ARE operator activity. Heartbeats are
    /// ADR-138-session-only, so a plain roaming target has no other
    /// keepalive — without this touch its slot goes stale during active
    /// control and the target's own watcher sweep reaps it mid-use (the
    /// controller-side counterpart lives in `send_input_events`).
    pub fn note_inbound_tunnel_activity(&self, peer: &str) {
        let now_ms = self.shared.clock.unix_ms();
        if let Ok(mut guard) = self.shared.active_input_tunnel.lock() {
            if let Some(session) = guard.as_mut() {
                if session.peer_id == peer {
                    session.last_activity_ms = now_ms;
                }
            }
        }
        if let Ok(mut guard) = self.shared.remote_session.lock() {
            if let Some(session) = guard.as_mut() {
                if session.state.peer_id == peer {
                    session.state.last_activity_ms = now_ms;
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // ADR-138 remote desktop session mode.
    //
    // A session is a single permanent Enter: seat → Remote + focused=true,
    // with no boundary semantics on either side. The wire format is unchanged
    // (`InputEvent::to_frame`/`from_frame`), only the Enter source differs —
    // session establishment instead of an edge crossing. `InputClient`'s
    // focused gating, seq dedup, and `release_all_inputs` flush are reused
    // verbatim.
    // ------------------------------------------------------------------

    /// Query status of active virtual input tunnel session and governance policy.
    pub fn input_tunnel_status(&self) -> InputTunnelStatusReport {
        let now_ms = self.shared.clock.unix_ms();
        // Sticky app-switch chord silence commit (1s watcher piggyback): a
        // held Alt older than the silence window gets its key-UP injected so
        // the Windows overlay commits even if no further swipe or real input
        // ever arrives (user swiped twice and just rested their hand).
        // Lock-order discipline: every other chord toucher (drive_input_key,
        // drive_input_button, drive_gesture_swipe) holds `input_engine` and
        // THEN locks the chord; holding the chord and nesting the engine
        // here is the reverse order — an ABBA window freezing the hook
        // thread. So the commit is strictly two-section: take the pending
        // commit under the chord lock and RELEASE it, then build the key-up
        // events under the engine lock. `take_commit` is one-shot, so any
        // interleaving toucher between the sections sees an empty chord (no
        // double commit, no lost commit).
        let chord_pending = {
            let mut chord = self.shared.gesture_sticky_chord.lock().expect("chord");
            if chord.is_active()
                && now_ms.saturating_sub(chord.last_swipe_ms)
                    >= tetherly_core::gesture_map::STICKY_CHORD_SILENCE_MS
            {
                Some(chord.take_commit())
            } else {
                None
            }
        };
        let chord_events = chord_pending.map(|ups| {
            let mut server = self.shared.input_engine.lock().expect("engine");
            let base = server.next_seq();
            let evs: Vec<InputEvent> = ups
                .iter()
                .enumerate()
                .map(|(i, s)| InputEvent::key(base + i as u64, s.code, s.down, 0))
                .collect();
            if evs.is_empty() {
                server.note_seq(base);
            } else {
                server.note_seq(evs.last().unwrap().seq);
            }
            evs
        });
        if let Some(events) = chord_events.filter(|e| !e.is_empty()) {
            if let Err(e) = self.send_input_events(events, "gesture_chord_commit") {
                tracing::warn!(error = %e, "sticky chord silence commit failed to send");
            } else {
                tracing::debug!("sticky app-switch chord committed on silence");
            }
        }
        let policy = self.input_policy();
        let mut guard = self
            .shared
            .active_input_tunnel
            .lock()
            .expect("active_input_tunnel");

        let is_timed_out = if let Some(ref session) = *guard {
            // An engine seat parked in Remote IS active use, even when not a
            // single event flows: the operator is sitting on the remote
            // machine (Deskflow model — you stay controlling until you push
            // back). Reaping a roaming stint here didn't just drop a slot —
            // the 1s watcher immediately re-armed a fresh session, each re-arm
            // ships a same-peer takeover request, and the target's
            // polite-takeover branch DEMOTED the live stint (production
            // 2026-11-13, v0.2.27: perpetual started→idle_timeout→started
            // loop every ~11s in the audit trail, keyboard dead mid-stint;
            // the strandings then rescue the seat and the operator is bounced
            // to the local machine). The idle clock therefore governs
            // LEFTOVER slots (seat Local); a roaming stint ends through the
            // roaming machinery (push-back / Leave / rescue), not the sweep.
            // Stranded Remote seats are still cleaned by the watcher's
            // reconcile (it keys on channel state, not this slot).
            let roaming = self.input_engine_seat() == CursorSeat::Remote
                || (session.role == InputTunnelRole::Target
                    && self.input_seat() == Some(CursorSeat::Remote));
            if policy.idle_timeout_secs == 0 || roaming {
                false
            } else {
                let timeout_ms = (policy.idle_timeout_secs as u64) * 1000;
                now_ms.saturating_sub(session.last_activity_ms) > timeout_ms
            }
        } else {
            false
        };

        if is_timed_out {
            if let Some(session) = guard.take() {
                drop(guard);
                let alias = DeviceId::parse(&session.peer_id)
                    .ok()
                    .and_then(|id| self.peer_alias(&id))
                    .unwrap_or_else(|| session.peer_id.clone());

                self.emit(UiEvent::input_tunnel_session_closed(
                    &session.session_id,
                    &session.peer_id,
                    &alias,
                    "idle timeout exceeded",
                    now_ms,
                ));
                self.record_audit(
                    AuditCategory::Security,
                    AuditSeverity::Notice,
                    "input_tunnel_idle_timeout",
                    Some(session.peer_id.clone()),
                    format!(
                        "Input tunnel session {} closed due to idle timeout",
                        session.session_id
                    ),
                    true,
                );
                let accessibility_trusted = crate::platform::is_accessibility_trusted();
                let capture_active = self.shared.input_capture_active.load(Ordering::SeqCst);
                return InputTunnelStatusReport {
                    ok: true,
                    active: false,
                    session: None,
                    policy,
                    accessibility_trusted,
                    capture_active,
                    timestamp_ms: now_ms,
                };
            }
        }

        let accessibility_trusted = crate::platform::is_accessibility_trusted();
        let capture_active = self.shared.input_capture_active.load(Ordering::SeqCst);
        if accessibility_trusted && !capture_active && (guard.is_some() || policy.edge.is_some()) {
            let _ = self.ensure_input_capture();
        }
        let capture_active = self.shared.input_capture_active.load(Ordering::SeqCst);

        let (active, session) = match *guard {
            Some(ref s) => (true, Some(s.clone())),
            None => (false, None),
        };

        InputTunnelStatusReport {
            ok: true,
            active,
            session,
            policy,
            accessibility_trusted,
            capture_active,
            timestamp_ms: now_ms,
        }
    }

    /// Request virtual peripheral input tunnel attachment to a target peer.
    pub async fn input_tunnel_attach(
        &self,
        peer_query: &str,
        edge: Option<DisplayEdge>,
        x: Option<i32>,
        y: Option<i32>,
    ) -> Result<InputTunnelDecisionReport, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        let peer_id = self.resolve_peer(peer_query)?;
        let peer_str = peer_id.to_string();

        if self.embedded_remote_session_peer().as_deref() == Some(peer_str.as_str()) {
            return Err(CoreError::InvalidPayload(
                "peer is currently in an embedded remote desktop session".to_string(),
            ));
        }

        let policy = self.input_policy();
        if !policy.enabled {
            return Err(CoreError::InvalidPayload(
                "input tunnel sharing disabled".to_string(),
            ));
        }
        let profile = self.peer_profile(&peer_id);
        if !policy.is_outbound_peer_eligible(&profile) {
            return Err(CoreError::InvalidPayload(
                "peer not eligible under input policy".to_string(),
            ));
        }

        let session_id = next_tunnel_session_id(now_ms);
        let my_id = self.shared.identity.device_id().to_string();
        let configured_edge: Option<DisplayEdge> = edge
            .or_else(|| {
                policy
                    .edge
                    .as_deref()
                    .and_then(|e| e.parse::<DisplayEdge>().ok())
            })
            .or_else(|| {
                let layout = self.shared.topology_layout.lock().expect("topology_layout");
                layout.neighbors.iter().find_map(|(de, n)| {
                    if n.peer_id == peer_str {
                        Some(*de)
                    } else {
                        None
                    }
                })
            });

        let req_frame = InputTunnelRequestFrame {
            session_id: session_id.clone(),
            client_device_id: my_id,
            requested_edge: configured_edge,
            entry_x: x,
            entry_y: y,
            timestamp_ms: now_ms,
        };

        // Pre-arm BEFORE the request hits the wire. The comment above the
        // callee always promised this ("pre-arms the controller session
        // before the request is answered"), but the arm actually happened
        // after `send_to` — on a loaded runtime the peer's ACCEPTED resp can
        // be processed before this task resumes, and `receive_input_tunnel_resp`
        // drops a resp that finds no armed session, dead-ending the takeover
        // (m3_11, ubuntu CI 2026-11-11: server=Some(Target), client=None).
        {
            let mut guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            *guard = Some(ActiveInputTunnelSession {
                session_id: session_id.clone(),
                peer_id: peer_str.clone(),
                role: InputTunnelRole::Controller,
                requested_edge: configured_edge,
                entry_x: x,
                entry_y: y,
                capture_width: None,
                capture_height: None,
                started_at_ms: now_ms,
                last_activity_ms: now_ms,
                pre_arm_epoch: next_pre_arm_epoch(),
            });
        }
        // Never reuse an existing outbound channel across an attach: on a
        // takeover the demoted peer tears its side of the old connection
        // down (input_stop), so the previous channel is dying by design —
        // reusing it would leave this controller with a dead channel and no
        // rebuild. Drop it and dial fresh.
        //
        // v0.2.32: dropped BEFORE the request hits the wire. The peer's
        // ACCEPT resp can be processed while this task is still inside
        // `send_to`; the resp path then dials channel gen N, and a drop
        // placed after the send threw that fresh channel away and forced a
        // second dial (gen N+1) on the first drive — production trace
        // showed two `channel_open` per takeover and a stalled first entry.
        *self.shared.input_out.lock().expect("input_out") = None;
        *self.shared.input_out_ip.lock().expect("input_out_ip") = None;
        *self.shared.input_out_peer.lock().expect("input_out_peer") = None;
        let inner = req_frame.to_frame()?;
        tracing::info!(session_id = %session_id, peer = %peer_str, "input tunnel attach: controller session pre-armed");
        if let Err(e) = self.send_to(&peer_id, inner).await {
            // Roll the pre-arm back — no request on the wire, no grant.
            warn!(session_id = %session_id, peer = %peer_str, %e, "input tunnel attach: send failed; pre-arm rolled back");
            let mut guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            if guard.as_ref().is_some_and(|s| s.session_id == session_id) {
                *guard = None;
            }
            return Err(CoreError::InvalidPayload(format!(
                "failed to send input tunnel request to peer: {e}"
            )));
        }

        let effective_edge: tetherly_core::ScreenEdge = configured_edge
            .map(Into::into)
            .unwrap_or(tetherly_core::ScreenEdge::Right);
        self.shared
            .input_engine
            .lock()
            .expect("engine")
            .set_edge(effective_edge);

        let _ = self.ensure_input_capture();
        // A NEW controller session must not inherit engine state from the
        // previous stint. A leftover Remote seat (a takeover demotes this
        // node mid-roam without resetting the seat) makes attach_input_server
        // replay the stale rem via resume_remote and permanently blocks the
        // fresh edge crossing — production showed the cursor emerging
        // mid-screen instead of at the mapped entry. Frames buffered across
        // the session boundary belong to the dead session too.
        let cleared_remote_engine = {
            let mut engine = self.shared.input_engine.lock().expect("engine");
            if engine.seat() == CursorSeat::Remote {
                engine.clear_stale_remote();
                self.shared
                    .input_buffered_frames
                    .lock()
                    .expect("buffered")
                    .clear();
                true
            } else {
                false
            }
        };
        let was_remote_seat = {
            let mut seat = self.shared.input_seat.lock().expect("seat");
            let was = *seat == Some(CursorSeat::Remote);
            if cleared_remote_engine || was {
                *seat = Some(CursorSeat::Local);
            }
            was
        };
        if cleared_remote_engine || was_remote_seat {
            self.emit(UiEvent::input_seat_changed(
                "local",
                true,
                Some(peer_str.clone()),
            ));
            info!(
                %peer_id,
                cleared_remote_engine,
                was_remote_seat,
                "tunnel attach: reset stale remote seat to local; next edge push crosses fresh"
            );
        }
        if let Err(e) = self.open_input_settled(&peer_id).await {
            // A takeover demotes the peer right as this dial races its
            // teardown; a single failure would leave a LIVE session with a
            // DEAD channel until the next watcher tick — every edge push in
            // that window is silently eaten ("occasionally can't cross").
            // Retry briefly before giving up; the watcher remains the
            // backstop.
            let mut last_err = Some(e);
            for _ in 0..3u8 {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                match self.open_input_settled(&peer_id).await {
                    Ok(()) => {
                        last_err = None;
                        break;
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            if let Some(e) = last_err {
                warn!(%peer_id, %e, "input channel open during tunnel attach failed after retries");
            }
        }

        Ok(InputTunnelDecisionReport {
            ok: true,
            action: "attach".to_string(),
            session_id: Some(session_id),
            peer_id: Some(peer_str),
            role: Some(InputTunnelRole::Controller),
            message: "input tunnel request sent to peer".to_string(),
            timestamp_ms: now_ms,
        })
    }

    /// Release the active virtual input tunnel session.
    pub async fn input_tunnel_release(
        &self,
        reason: Option<&str>,
    ) -> Result<InputTunnelDecisionReport, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        let reason_str = reason.unwrap_or("user requested release");
        let sanitized_reason = InputTunnelValidator::sanitize_reason(reason_str);

        let session = self.release_input_tunnel_local(&sanitized_reason);

        if let Some(session) = session {
            let peer_id = DeviceId::parse(&session.peer_id).ok();

            let rel_frame = InputTunnelReleaseFrame {
                session_id: session.session_id.clone(),
                exit_edge: session.requested_edge,
                return_x: session.entry_x,
                return_y: session.entry_y,
                reason: sanitized_reason.clone(),
                timestamp_ms: now_ms,
            };

            if let Some(peer) = peer_id {
                if let Ok(inner) = rel_frame.to_frame() {
                    let _ = self.send_to(&peer, inner).await;
                }
            }

            Ok(InputTunnelDecisionReport {
                ok: true,
                action: "release".to_string(),
                session_id: Some(session.session_id),
                peer_id: Some(session.peer_id),
                role: Some(session.role),
                message: format!("input tunnel session released: {}", sanitized_reason),
                timestamp_ms: now_ms,
            })
        } else {
            Ok(InputTunnelDecisionReport {
                ok: true,
                action: "release".to_string(),
                session_id: None,
                peer_id: None,
                role: None,
                message: "no active input tunnel session to release".to_string(),
                timestamp_ms: now_ms,
            })
        }
    }

    /// Synchronously end the active input tunnel grant (if any) and restore
    /// the local seat. No frame is sent to the peer — callers that must
    /// notify the peer use the async [`Self::input_tunnel_release`]; the
    /// session-end paths (engine return, inbound Leave, peer gone, input
    /// stop) call this one because they run on sync hot paths and the peer
    /// learns of the end through its own Leave/release handling.
    ///
    /// Production 2026-11-11: the target's tunnel survived the control
    /// session's end (edge return processed the Leave, seat went Local, but
    /// `active_input_tunnel` kept role Target). Every local mouse event was
    /// then routed into the reverse-takeover arming branch — the normal
    /// edge-crossing path never ran and Windows could not cross into the
    /// Mac until the tunnel was manually released.
    pub fn release_input_tunnel_local(&self, reason: &str) -> Option<ActiveInputTunnelSession> {
        let session = {
            let mut guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            guard.take()
        };
        let session = session?;
        info!(
            reason,
            role = ?session.role,
            peer = %session.peer_id,
            session_id = %session.session_id,
            "input tunnel grant released"
        );
        self.trace_input(
            "release",
            format!(
                "{reason} role={:?} peer={} session={}",
                session.role, session.peer_id, session.session_id
            ),
        );

        let now_ms = self.shared.clock.unix_ms();
        let sanitized_reason = InputTunnelValidator::sanitize_reason(reason);
        *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
        // Leaving the remote seat with a sticky app-switch chord held: drop
        // the chord WITHOUT injecting the Alt-up (the outbound channel is
        // dying with this grant; a key-up racing teardown adds nothing) —
        // clearing the state is what matters, so the NEXT stint never
        // inherits a phantom held modifier.
        {
            let mut chord = self.shared.gesture_sticky_chord.lock().expect("chord");
            if chord.is_active() {
                let _ = chord.take_commit();
                tracing::debug!(reason, "sticky app-switch chord dropped on seat release");
            }
        }
        // The peer screen belongs to this grant; the next peer may differ.
        self.shared
            .input_engine
            .lock()
            .expect("engine")
            .set_remote_screen(None);
        if session.role == InputTunnelRole::Controller {
            // v0.2.37: a grant release (takeover demotion, operator stop)
            // ends a stint the edge return never saw; restore the cursor
            // the same way the return does.
            self.trace_input("cursor_restore", format!("grant released: {reason}"));
        }
        self.disarm_input_capture();
        crate::platform::restore_arrow_cursor();
        self.reset_reverse_arming_state();
        let alias = DeviceId::parse(&session.peer_id)
            .ok()
            .and_then(|id| self.peer_alias(&id))
            .unwrap_or_else(|| session.peer_id.clone());

        self.emit(UiEvent::input_seat_changed(
            "local",
            false,
            Some(session.peer_id.clone()),
        ));
        self.emit(UiEvent::input_tunnel_session_closed(
            &session.session_id,
            &session.peer_id,
            &alias,
            &sanitized_reason,
            now_ms,
        ));

        self.record_audit(
            AuditCategory::Security,
            AuditSeverity::Notice,
            "input_tunnel_closed",
            Some(session.peer_id.clone()),
            format!(
                "Input tunnel session {} released: {}",
                session.session_id, sanitized_reason
            ),
            true,
        );

        Some(session)
    }

    /// Returns the current input tunneling and virtual peripheral sharing policy.
    pub fn input_policy(&self) -> InputTunnelPolicy {
        self.shared
            .input_policy
            .lock()
            .expect("input_policy")
            .clone()
    }

    /// Hot-path accessors: read a single policy field without deep-cloning
    /// the whole struct (Vec<String> allowlists + Options) per input event.
    /// Callers on the per-move / per-key / per-wheel paths MUST use these
    /// instead of `input_policy()` — see the no-policy-clone invariant noted
    /// in `maybe_auto_reverse`.
    pub(super) fn policy_edge_str(&self) -> Option<String> {
        self.shared
            .input_policy
            .lock()
            .expect("input_policy")
            .edge
            .clone()
    }

    pub(super) fn input_policy_flags(&self) -> (bool, bool, bool) {
        let p = self.shared.input_policy.lock().expect("input_policy");
        (p.enabled, p.allow_keyboard, p.allow_mouse)
    }

    pub(super) fn input_policy_allows_outbound_peer(&self, peer_id: &DeviceId) -> bool {
        let profile = self.peer_profile(peer_id);
        self.shared
            .input_policy
            .lock()
            .expect("input_policy")
            .is_outbound_peer_eligible(&profile)
    }

    /// Status and configuration report for input policy.
    pub fn input_policy_report(&self) -> InputTunnelPolicyReport {
        InputTunnelPolicyReport {
            ok: true,
            policy: self.input_policy(),
            message: "input policy report".to_string(),
        }
    }

    /// Update input tunneling policy and persist to disk atomically with 0o600 permissions.
    pub fn set_input_policy(
        &self,
        mut policy: InputTunnelPolicy,
    ) -> Result<InputTunnelPolicyReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        policy.sanitize();
        // A keymap switch reinterprets every subsequent key event. If a
        // modifier is currently held under the old mapping, its release
        // would be remapped differently and the remote key stays stuck
        // until the next seat change; a Leave+Enter cycle flushes all held
        // inputs on the client and re-enters at the same position.
        let prev_policy = self.input_policy();
        let was_inbound_blocked = self.is_input_inbound_blocked();
        let keymap_changed = prev_policy.keymap != policy.keymap;
        let lock_mode_changed = prev_policy.lock_mode != policy.lock_mode;
        save_input_policy(&self.shared.cfg.data_dir, &policy)
            .map_err(|e| CoreError::File(format!("failed to save input_policy.json: {e}")))?;
        *self.shared.input_policy.lock().expect("input_policy") = policy.clone();
        self.shared
            .input_policy_enabled
            .store(policy.enabled, Ordering::Release);
        self.shared
            .input_allow_inbound
            .store(policy.allow_inbound_control, Ordering::Release);
        self.shared.input_lock_mode_both.store(
            policy.lock_mode == crate::store::InputLockMode::Both,
            Ordering::Release,
        );
        self.shared
            .input_crossing_modifier
            .store(policy.crossing_modifier.as_u8(), Ordering::Release);
        self.shared
            .input_policy_version
            .fetch_add(1, Ordering::Release);
        if self.is_input_capture_active() {
            crate::platform::hotkeys::set_hotkey_release_enabled(policy.hotkey_release_enabled);
        }
        if let Some(edge) = policy
            .edge
            .as_deref()
            .and_then(|e| e.parse::<tetherly_core::ScreenEdge>().ok())
        {
            self.shared
                .input_engine
                .lock()
                .expect("engine")
                .set_edge(edge);
        }

        if !policy.enabled && self.input_engine_seat() == CursorSeat::Remote {
            let _ = self.rescue_seat_to_local(false);
        } else if !was_inbound_blocked
            && self.is_input_inbound_blocked()
            && self.active_tunnel_role() == Some(InputTunnelRole::Target)
        {
            self.notify_and_release_target_inbound_blocked();
        } else if lock_mode_changed && self.input_lock_snapshot().locked {
            let peer = self
                .shared
                .input_peer
                .lock()
                .expect("input_peer")
                .as_ref()
                .map(|p| p.to_string());
            self.emit(UiEvent::input_seat_changed(
                self.input_seat_str(),
                self.input_channel_open_sync(),
                peer,
            ));
        }

        if keymap_changed && self.input_channel_open_sync() {
            let events = {
                let mut engine = self.shared.input_engine.lock().expect("engine");
                engine.refresh_remote_session();
                engine.drain()
            };
            if let Err(e) = self.send_input_events(events, "keymap_refresh") {
                tracing::warn!(%e, "keymap change: failed to flush remote session");
            }
        }

        self.emit(UiEvent::input_tunnel_policy_changed(
            policy.enabled,
            policy.allow_inbound_control,
            policy.allow_keyboard,
            policy.allow_mouse,
            policy.hotkey_release_enabled,
            policy.idle_timeout_secs,
            policy.allowed_groups.clone(),
            policy.allowed_tags.clone(),
            policy
                .allowed_types
                .iter()
                .map(|t| t.as_str().to_string())
                .collect(),
            policy.keymap.clone(),
            policy.edge.clone(),
            policy.wheel_speed,
            now,
        ));

        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "input_tunnel_policy_changed",
            None::<String>,
            format!(
                "Updated input policy: enabled={}, allow_inbound={}, keyboard={}, mouse={}, timeout={}s, keymap={:?}, edge={:?}, wheel_speed={:.2}",
                policy.enabled,
                policy.allow_inbound_control,
                policy.allow_keyboard,
                policy.allow_mouse,
                policy.idle_timeout_secs,
                policy.keymap,
                policy.edge,
                policy.wheel_speed
            ),
            true,
        );

        Ok(InputTunnelPolicyReport {
            ok: true,
            policy,
            message: "input policy updated".to_string(),
        })
    }

    /// Partially update input tunneling policy and persist to disk.
    pub fn update_input_policy(
        &self,
        update: InputTunnelPolicyUpdate,
    ) -> Result<InputTunnelPolicyReport, CoreError> {
        let mut policy = self.input_policy();
        if let Some(v) = update.enabled {
            policy.enabled = v;
        }
        if let Some(v) = update.allow_inbound_control {
            policy.allow_inbound_control = v;
        }
        if let Some(v) = update.allow_keyboard {
            policy.allow_keyboard = v;
        }
        if let Some(v) = update.allow_mouse {
            policy.allow_mouse = v;
        }
        if let Some(v) = update.hotkey_release_enabled {
            policy.hotkey_release_enabled = v;
        }
        if let Some(v) = update.idle_timeout_secs {
            policy.idle_timeout_secs = v;
        }
        if let Some(v) = update.allowed_groups {
            policy.allowed_groups = v;
        }
        if let Some(v) = update.allowed_tags {
            policy.allowed_tags = v;
        }
        if let Some(v) = update.allowed_types {
            policy.allowed_types = v;
        }
        if let Some(v) = update.keymap {
            policy.keymap = Some(v);
        }
        if let Some(v) = update.edge {
            policy.edge = Some(v);
        }
        if let Some(v) = update.wheel_speed {
            if v > 0.0 && v <= 20.0 {
                policy.wheel_speed = v;
            }
        }
        self.set_input_policy(policy)
    }

    /// Role of this node in the currently active input tunnel, if any.
    pub fn active_tunnel_role(&self) -> Option<tetherly_core::InputTunnelRole> {
        self.shared
            .active_input_tunnel
            .lock()
            .expect("active_input_tunnel")
            .as_ref()
            .map(|s| s.role)
    }

    /// Ensure `active_input_tunnel` and `input_engine.edge()` match `peer` when
    /// `InputKind::Enter` arrives over a persistent `45719` channel (e.g. when
    /// another idle peer's pre-arm had last written `active_input_tunnel`).
    pub(super) fn sync_target_tunnel_on_enter(&self, peer: &DeviceId) {
        if self.remote_session_locks_local_roaming() {
            return;
        }
        let peer_str = peer.to_string();
        let target_edge: tetherly_core::ScreenEdge = {
            let tun_edge = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel")
                .as_ref()
                .and_then(|s| {
                    if s.role == InputTunnelRole::Target && s.peer_id == peer_str {
                        s.requested_edge
                    } else {
                        None
                    }
                });
            if let Some(e) = tun_edge {
                let se: tetherly_core::ScreenEdge = e.into();
                se.opposite()
            } else if let Some(e) = self.policy_edge_str().as_deref() {
                e.parse::<tetherly_core::ScreenEdge>()
                    .unwrap_or(tetherly_core::ScreenEdge::Right)
            } else {
                let layout = self.shared.topology_layout.lock().expect("topology_layout");
                layout
                    .neighbors
                    .iter()
                    .find_map(|(de, n)| {
                        if n.peer_id == peer_str {
                            Some((*de).into())
                        } else {
                            None
                        }
                    })
                    .unwrap_or(tetherly_core::ScreenEdge::Right)
            }
        };
        {
            let mut engine = self.shared.input_engine.lock().expect("engine");
            engine.set_edge(target_edge);
            let (_, _, ew, eh) = crate::platform::cached_virtual_desktop_bounds();
            engine.resize(ew.max(1), eh.max(1));
        }
        let now_ms = self.shared.clock.unix_ms();
        let (width, height) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            (layout.display.width, layout.display.height)
        };
        let mut guard = self
            .shared
            .active_input_tunnel
            .lock()
            .expect("active_input_tunnel");
        let needs_sync = match guard.as_ref() {
            Some(s) => s.role == InputTunnelRole::Target && s.peer_id != peer_str,
            None => true,
        };
        if needs_sync {
            let req_edge: DisplayEdge = target_edge.opposite().into();
            *guard = Some(ActiveInputTunnelSession {
                session_id: next_tunnel_session_id(now_ms),
                peer_id: peer_str,
                role: InputTunnelRole::Target,
                requested_edge: Some(req_edge),
                entry_x: None,
                entry_y: None,
                capture_width: Some(width),
                capture_height: Some(height),
                started_at_ms: now_ms,
                last_activity_ms: now_ms,
                pre_arm_epoch: next_pre_arm_epoch(),
            });
        }
    }
}
