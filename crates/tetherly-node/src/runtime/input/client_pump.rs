// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime `client_pump` handlers split from `runtime/input.rs`.

use super::*;
use tetherly_net::relay::RelayStream;
use tetherly_net::session::SessionIo;
use tokio::net::TcpStream;

pub(crate) trait InputChannelStream: SessionIo {
    fn configure_input_socket(&self);
}

impl InputChannelStream for TcpStream {
    fn configure_input_socket(&self) {
        crate::platform::configure_low_latency_input_tcp(self);
    }
}

impl InputChannelStream for RelayStream {
    fn configure_input_socket(&self) {
        self.configure_low_latency();
    }
}

impl Node {
    pub(crate) async fn accept_input<S: InputChannelStream>(
        &self,
        stream: S,
        addr: SocketAddr,
    ) -> Result<(), tetherly_net::NetError> {
        stream.configure_input_socket();
        let mut cfg = self.session_config_inner(true);
        cfg.pin = None;
        cfg.is_relayed = Self::is_relay_synth_addr(addr);
        let sess = match accept_session(stream, addr, &cfg).await {
            Ok(s) => s,
            Err(e) => {
                self.shared.telemetry.record_handshake_failed();
                return Err(e);
            }
        };
        self.admit_channel(&sess, None, "input")?;
        if sess
            .peer_hello
            .caps
            .iter()
            .any(|c| c == tetherly_core::INPUT_ROLE_TARGET_CAP)
        {
            let sid = tetherly_core::parse_session_cap(&sess.peer_hello.caps)
                .ok_or(tetherly_net::NetError::InputRequiresTrust)?;
            if !self.validate_reverse_mirror_attach(&sess.peer_id, &sid, true) {
                tracing::warn!(
                    peer = %sess.peer_id,
                    session_id = %sid,
                    "rejected unauthorized reverse inputrole=target attach"
                );
                self.record_audit(
                    AuditCategory::Security,
                    AuditSeverity::Warning,
                    "reverse_mirror_input_rejected",
                    Some(sess.peer_id.to_string()),
                    format!("Rejected unauthorized reverse input attach for session {sid}"),
                    false,
                );
                return Err(tetherly_net::NetError::InputRequiresTrust);
            }
            let peer_str = sess.peer_id.to_string();
            self.attach_remote_session_input(sess, addr);
            if self.send_remote_session_enter().is_ok() {
                let mut guard = self.shared.remote_session.lock().expect("remote_session");
                if let Some(s) = guard.as_mut() {
                    if s.state.session_id == sid
                        && s.machine.phase == tetherly_core::RemoteSessionPhase::Streaming
                    {
                        let _ = s.machine.input_enabled();
                    }
                }
            }
            self.mark_reverse_mirror_attached(&sid, true);
            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Notice,
                "reverse_mirror_controlling",
                Some(peer_str),
                format!("Reverse mirror {sid} entered Controlling"),
                true,
            );
            return Ok(());
        }
        self.attach_input_client(sess).await;
        Ok(())
    }

    pub(crate) async fn attach_input_client(&self, mut sess: ActiveSession) {
        let peer_id = sess.peer_id.clone();
        let peer_key = peer_id.clone();
        let client_gen = INPUT_CLIENT_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        // Do NOT overwrite `input_peer` while this node is actively controlling
        // another peer or while another peer holds the Remote seat on this
        // screen — an idle background 45719 accept from a 3rd device must not
        // clobber keymap/topology/supersession attribution.
        {
            let controlling = self.active_tunnel_role() == Some(InputTunnelRole::Controller);
            let remote_busy = self.input_seat() == Some(CursorSeat::Remote);
            let mut p_guard = self.shared.input_peer.lock().expect("input_peer");
            if p_guard.is_none() || (!controlling && !remote_busy) {
                *p_guard = Some(peer_id.clone());
            }
        }
        let real = self.shared.input_real_sink.clone();
        let mut client = InputClient::new(DualInputSink::new(real));
        let mut stop = self.shared.shutdown.subscribe();
        let node = self.clone_handle();
        let task = tokio::spawn(async move {
            let entry_moves_logged = std::sync::atomic::AtomicU32::new(0);
            let mut last_target_rect: Option<(i32, i32, u32, u32)> = None;
            let mut last_activity_note: Option<std::time::Instant> = None;
            let mut pending_inbound: Option<InnerFrame> = None;
            let mut pending_err: Option<tetherly_net::NetError> = None;
            let mut last_seat_synced: Option<CursorSeat> = None;
            let mut last_blocked_ver: u64 = u64::MAX;
            let mut last_policy_ver: u64 = u64::MAX;
            let mut cached_policy = (false, false, false);
            let mut last_slow_apply_warn: Option<std::time::Instant> = None;
            loop {
                if *stop.borrow() {
                    break;
                }
                let inbound = if let Some(frame) = pending_inbound.take() {
                    Ok(frame)
                } else if let Some(err) = pending_err.take() {
                    Err(err)
                } else {
                    tokio::select! {
                        _ = stop.changed() => {
                            if *stop.borrow() {
                                break;
                            }
                            continue;
                        }
                        inbound = sess.recv_inner() => inbound,
                    }
                };
                match inbound {
                    Ok(frame) => {
                        let blocked_ver = node
                            .shared
                            .blocked_version
                            .load(std::sync::atomic::Ordering::Acquire);
                        if blocked_ver != last_blocked_ver {
                            if node.is_blocked(peer_id.as_str()) {
                                warn!(peer = %peer_id, "input channel closed: peer was blocked");
                                break;
                            }
                            last_blocked_ver = blocked_ver;
                        }
                        let f_len = (frame.payload.len() + 12) as u64;
                        node.shared.telemetry.record_input_rx(f_len);
                        if let Ok(mut ev) = InputEvent::from_frame(&frame) {
                            let mut coalesced: u64 = 0;
                            if matches!(ev.kind, InputKind::Move { .. }) {
                                for _ in 0..256 {
                                    match sess.try_recv_inner() {
                                        Ok(Some(next_frame)) => {
                                            match InputEvent::from_frame(&next_frame) {
                                                Ok(next_ev)
                                                    if matches!(
                                                        next_ev.kind,
                                                        InputKind::Move { .. }
                                                    ) =>
                                                {
                                                    let nf_len =
                                                        (next_frame.payload.len() + 12) as u64;
                                                    node.shared.telemetry.record_input_rx(nf_len);
                                                    ev = next_ev;
                                                    coalesced += 1;
                                                }
                                                _ => {
                                                    pending_inbound = Some(next_frame);
                                                    break;
                                                }
                                            }
                                        }
                                        Ok(None) => break,
                                        Err(e) => {
                                            pending_err = Some(e);
                                            break;
                                        }
                                    }
                                }
                            } else if let InputKind::Wheel { mut dx, mut dy } = ev.kind {
                                for _ in 0..256 {
                                    match sess.try_recv_inner() {
                                        Ok(Some(next_frame)) => {
                                            match InputEvent::from_frame(&next_frame) {
                                                Ok(next_ev)
                                                    if matches!(
                                                        next_ev.kind,
                                                        InputKind::Wheel { .. }
                                                    ) =>
                                                {
                                                    if let InputKind::Wheel { dx: ndx, dy: ndy } =
                                                        next_ev.kind
                                                    {
                                                        let nf_len =
                                                            (next_frame.payload.len() + 12) as u64;
                                                        node.shared
                                                            .telemetry
                                                            .record_input_rx(nf_len);
                                                        dx = dx.saturating_add(ndx);
                                                        dy = dy.saturating_add(ndy);
                                                        ev.seq = next_ev.seq;
                                                        coalesced += 1;
                                                    }
                                                }
                                                _ => {
                                                    pending_inbound = Some(next_frame);
                                                    break;
                                                }
                                            }
                                        }
                                        Ok(None) => break,
                                        Err(e) => {
                                            pending_err = Some(e);
                                            break;
                                        }
                                    }
                                }
                                if dx == 0 && dy == 0 {
                                    if coalesced > 0 {
                                        node.shared.input_rx_moves_coalesced.fetch_add(
                                            coalesced,
                                            std::sync::atomic::Ordering::Relaxed,
                                        );
                                        node.shared.input_rx_burst_max.fetch_max(
                                            coalesced + 1,
                                            std::sync::atomic::Ordering::Relaxed,
                                        );
                                    }
                                    client.advance_seq_only(ev.seq);
                                    continue;
                                }
                                ev.kind = InputKind::Wheel { dx, dy };
                            }
                            if coalesced > 0 {
                                node.shared
                                    .input_rx_moves_coalesced
                                    .fetch_add(coalesced, std::sync::atomic::Ordering::Relaxed);
                                node.shared
                                    .input_rx_burst_max
                                    .fetch_max(coalesced + 1, std::sync::atomic::Ordering::Relaxed);
                            }
                            let is_move = matches!(ev.kind, InputKind::Move { .. });
                            let now = std::time::Instant::now();
                            let should_note_activity = !is_move
                                || last_activity_note.is_none_or(|prev| {
                                    now.duration_since(prev)
                                        >= std::time::Duration::from_millis(250)
                                });
                            if should_note_activity {
                                node.note_inbound_tunnel_activity(peer_id.as_str());
                                last_activity_note = Some(now);
                            }
                            // Unfocused ClipHint probes (`open_input` liveness
                            // checks from idle peers) must never overwrite
                            // `input_sink` or `input_seat`.
                            if matches!(ev.kind, InputKind::ClipHint) && !client.focused() {
                                let _ = client.apply(ev);
                                node.shared
                                    .input_rx_applied
                                    .store(client.applied(), Ordering::SeqCst);
                                continue;
                            }
                            let (foreign_remote_session, is_session_target) = {
                                let rs = node.shared.remote_session.lock().expect("remote_session");
                                let foreign = rs.as_ref().is_some_and(|s| {
                                    !s.embedded
                                        && (!s.role.is_receiving() || s.peer_id != peer_id.as_str())
                                });
                                let session_target = rs.as_ref().is_some_and(|s| {
                                    s.state.peer_id == peer_id.as_str()
                                        && s.state.role == InputTunnelRole::SessionTarget
                                });
                                (foreign, session_target)
                            };
                            if foreign_remote_session {
                                tracing::debug!(
                                    peer = %peer_id,
                                    kind = ?ev.kind,
                                    "ignoring 45719 input event from non-session peer during active remote session"
                                );
                                continue;
                            }
                            let check_another_peer_focused = || {
                                node.input_seat() == Some(CursorSeat::Remote)
                                    && node
                                        .shared
                                        .input_peer
                                        .lock()
                                        .expect("input_peer")
                                        .as_ref()
                                        .is_some_and(|p| p != &peer_id)
                            };
                            if !is_session_target && node.is_input_inbound_blocked() {
                                if client.focused() {
                                    node.notify_controller_inbound_blocked(&peer_id);
                                    client.advance_seq_only(ev.seq);
                                    client.on_peer_gone();
                                    if last_target_rect.take().is_some() {
                                        client.sink_mut().set_target_monitor_rect(None);
                                    }
                                    *node.shared.input_sink.lock().expect("sink") =
                                        client.sink().memory().clone();
                                    node.release_input_tunnel_local("inbound blocked");
                                    node.note_controller_left();
                                    let old_seat = {
                                        let mut seat_guard =
                                            node.shared.input_seat.lock().expect("seat");
                                        let old = *seat_guard;
                                        *seat_guard = Some(CursorSeat::Local);
                                        old
                                    };
                                    if old_seat != Some(CursorSeat::Local)
                                        || last_seat_synced != Some(CursorSeat::Local)
                                    {
                                        last_seat_synced = Some(CursorSeat::Local);
                                        node.emit(UiEvent::input_seat_changed(
                                            "local",
                                            true,
                                            Some(peer_id.to_string()),
                                        ));
                                    }
                                } else {
                                    client.advance_seq_only(ev.seq);
                                }
                                continue;
                            }
                            let is_fresh_seq = ev.seq > client.last_seq();
                            if is_fresh_seq && matches!(ev.kind, InputKind::Enter) {
                                // Guard against two physical mice fighting
                                // simultaneously: ignore a competing Enter if
                                // another peer actively moved within 1.5s.
                                if check_another_peer_focused() {
                                    let now_ms = node.shared.clock.unix_ms();
                                    let other_active = node
                                        .shared
                                        .active_input_tunnel
                                        .lock()
                                        .expect("active_input_tunnel")
                                        .as_ref()
                                        .is_some_and(|s| {
                                            s.role == InputTunnelRole::Target
                                                && s.peer_id != peer_id.as_str()
                                                && now_ms.saturating_sub(s.last_activity_ms) < 1500
                                        });
                                    if other_active {
                                        tracing::debug!(
                                            peer = %peer_id,
                                            "ignoring competing Enter while another controller is active"
                                        );
                                        continue;
                                    }
                                }
                                if node.active_tunnel_role() == Some(InputTunnelRole::Controller) {
                                    let _ = node.input_stop().await;
                                }
                                *node.shared.input_peer.lock().expect("input_peer") =
                                    Some(peer_id.clone());
                                node.sync_target_tunnel_on_enter(&peer_id);
                            } else if !matches!(ev.kind, InputKind::Enter)
                                && !client.focused()
                                && (node.active_tunnel_role() == Some(InputTunnelRole::Controller)
                                    || check_another_peer_focused())
                            {
                                client.advance_seq_only(ev.seq);
                                continue;
                            }
                            // Diagnostic (v0.1.81): log the entry placement
                            // moment — Enter and the first Move after it —
                            // so a mis-placed crossing cursor is attributable
                            // to the received rem coords vs the sink math.
                            // Low volume: one line per crossing + 2.
                            match &ev.kind {
                                InputKind::Enter if is_fresh_seq => {
                                    if node.shared.input_real_sink.is_some() {
                                        crate::platform::discard_pending_input_moves();
                                    }
                                    tracing::info!("apply: enter (crossing placement begins)");
                                    node.trace_input(
                                        "apply_enter",
                                        format!("controller {peer_id} entered this screen"),
                                    );
                                    node.note_controller_entered();
                                    entry_moves_logged.store(0, Ordering::SeqCst);
                                }
                                InputKind::Enter => {}
                                InputKind::Button { mask, down } => {
                                    #[cfg(target_os = "macos")]
                                    if *down && mask & tetherly_core::BTN_LEFT != 0 {
                                        let baseline_node = node.clone_handle();
                                        tokio::task::spawn_blocking(move || {
                                            baseline_node.record_drag_baseline();
                                        });
                                    }
                                    node.shared.input_rx_buttons.fetch_add(1, Ordering::SeqCst);
                                    node.trace_input(
                                        "apply_button",
                                        format!(
                                            "mask={mask} down={down} seq={} focused={}",
                                            ev.seq,
                                            client.focused()
                                        ),
                                    );
                                }
                                InputKind::Wheel { .. } => {
                                    node.shared.input_rx_wheel.fetch_add(1, Ordering::SeqCst);
                                }
                                InputKind::Key { .. } | InputKind::Unicode { .. } => {
                                    node.shared.input_rx_keys.fetch_add(1, Ordering::SeqCst);
                                }
                                InputKind::Move { x, y }
                                    if entry_moves_logged.fetch_add(1, Ordering::SeqCst) < 2 =>
                                {
                                    let (rx, ry) = (*x, *y);
                                    let (w, h) = crate::platform::screen_size();
                                    let px = ((rx.clamp(0, tetherly_core::SCREEN_UNITS) as i64
                                        * (w.saturating_sub(1) as i64)
                                        + tetherly_core::SCREEN_UNITS as i64 / 2)
                                        / (tetherly_core::SCREEN_UNITS as i64))
                                        as i32;
                                    let py = ((ry.clamp(0, tetherly_core::SCREEN_UNITS) as i64
                                        * (h.saturating_sub(1) as i64)
                                        + tetherly_core::SCREEN_UNITS as i64 / 2)
                                        / (tetherly_core::SCREEN_UNITS as i64))
                                        as i32;
                                    tracing::info!(
                                        rem_x = rx,
                                        rem_y = ry,
                                        px,
                                        py,
                                        "apply: entry move placed"
                                    );
                                }
                                _ => {}
                            }
                            // Mirror-fast path: Move frames dominate input
                            // traffic (up to 1000 Hz). Cloning the whole
                            // 256-entry trace per frame would cost dozens
                            // of heap allocs under the sink lock, so only
                            // the cursor scalars are synced; the trace is
                            // refreshed on every other event kind.
                            let policy_ver = node
                                .shared
                                .input_policy_version
                                .load(std::sync::atomic::Ordering::Acquire);
                            if policy_ver != last_policy_ver {
                                cached_policy = node.input_policy_flags();
                                last_policy_ver = policy_ver;
                            }
                            let (_, allow_keyboard, allow_mouse) = cached_policy;
                            client.set_allow_keyboard(allow_keyboard);
                            client.set_allow_mouse(allow_mouse);
                            let is_leave = matches!(ev.kind, InputKind::Leave);
                            if is_move {
                                let target_rect = if is_session_target {
                                    *node
                                        .shared
                                        .screen_active_display_rect
                                        .lock()
                                        .expect("active_display_rect")
                                } else {
                                    None
                                };
                                if target_rect != last_target_rect {
                                    client.sink_mut().set_target_monitor_rect(target_rect);
                                    last_target_rect = target_rect;
                                }
                            }
                            let ev_kind_clone = if !is_move && !is_leave {
                                Some(ev.kind)
                            } else {
                                None
                            };
                            // v0.2.89 / v0.4.5: if LMB is held on `Leave`, hold off releasing
                            // physical LMB and probe the OS drag in a DETACHED task so a quick
                            // reconnect/pre-arm on `45719` (`input_client_task` abort) cannot
                            // cancel the in-flight probe (the HTTP 404 probe-waiter bug).
                            // During a remote desktop `SessionTarget` stint, `Leave` /
                            // `ReleaseAll` only flushes held keys and never triggers drag
                            // probes, Esc injection, or edge cursor parking.
                            let probe_lmb = is_leave
                                && is_fresh_seq
                                && !is_session_target
                                && client.take_left_button_for_drag_probe();
                            let applied_before = client.applied();
                            let ev_kind_name = match &ev.kind {
                                InputKind::Enter => "enter",
                                InputKind::Leave => "leave",
                                InputKind::Move { .. } => "move",
                                InputKind::Button { .. } => "button",
                                InputKind::Wheel { .. } => "wheel",
                                InputKind::Key { .. } => "key",
                                InputKind::ClipHint => "clip_hint",
                                InputKind::Unicode { .. } => "unicode",
                                InputKind::Touch { .. } => "touch",
                                InputKind::DeviceAction { .. } => "device_action",
                            };
                            let ev_seq = ev.seq;
                            let apply_started = std::time::Instant::now();
                            let apply_res = client.apply(ev);
                            let apply_us = apply_started.elapsed().as_micros() as u64;
                            if apply_us >= 100_000
                                && last_slow_apply_warn.is_none_or(|prev| {
                                    prev.elapsed() >= std::time::Duration::from_secs(2)
                                })
                            {
                                last_slow_apply_warn = Some(std::time::Instant::now());
                                tracing::warn!(
                                    elapsed_ms = apply_us / 1000,
                                    kind = ev_kind_name,
                                    peer = %peer_id,
                                    "slow input client.apply detected"
                                );
                            }
                            node.shared
                                .input_apply_last_us
                                .store(apply_us, std::sync::atomic::Ordering::Relaxed);
                            node.shared
                                .input_apply_max_us
                                .fetch_max(apply_us, std::sync::atomic::Ordering::Relaxed);
                            node.shared
                                .input_rx_applied
                                .store(client.applied(), Ordering::SeqCst);
                            node.shared
                                .input_rx_dropped
                                .store(client.dropped(), Ordering::SeqCst);
                            if let Ok(leave_opt) = apply_res {
                                if is_leave && client.applied() > applied_before {
                                    if is_session_target {
                                        client.release_all_inputs();
                                    } else {
                                        node.release_input_tunnel_local("controller left roaming");
                                        node.note_controller_left();
                                        if probe_lmb {
                                            let baseline = node.drag_baseline();
                                            let leave_epoch =
                                                crate::platform::cursor_baseline_epoch();
                                            let leave_reverse_move = *node
                                                .shared
                                                .reverse_last_move
                                                .lock()
                                                .expect("reverse_move");
                                            let leave_reverse_pos = *node
                                                .shared
                                                .reverse_last_pos
                                                .lock()
                                                .expect("reverse_pos");
                                            let probe_node = node.clone_handle();
                                            let ctrl_peer = peer_id.clone();
                                            tokio::spawn(async move {
                                                let mut handoff_files =
                                                    probe_node.probe_drag_files(baseline).await;
                                                if !handoff_files.is_empty() {
                                                    probe_node.cancel_local_drag();
                                                    tokio::time::sleep(
                                                        std::time::Duration::from_millis(30),
                                                    )
                                                    .await;
                                                }
                                                probe_node.release_local_lmb();
                                                if !handoff_files.is_empty() {
                                                    let mut relay = probe_node
                                                        .take_pending_drag_relay(&ctrl_peer);
                                                    if relay.is_none()
                                                        && probe_node
                                                            .peer_has_cap(&ctrl_peer, DRAG_HOP_CAP)
                                                    {
                                                        tokio::time::sleep(
                                                            std::time::Duration::from_millis(15),
                                                        )
                                                        .await;
                                                        relay = probe_node
                                                            .take_pending_drag_relay(&ctrl_peer);
                                                    }
                                                    if let Some((hop_target, already_released)) =
                                                        relay
                                                    {
                                                        probe_node
                                                            .start_relayed_outgoing_drag(
                                                                hop_target,
                                                                std::mem::take(&mut handoff_files),
                                                                already_released,
                                                            )
                                                            .await;
                                                    } else {
                                                        info!(
                                                            peer = %ctrl_peer,
                                                            count = handoff_files.len(),
                                                            "file drag carried back to the controller"
                                                        );
                                                        probe_node.spawn_handoff(
                                                            ctrl_peer,
                                                            std::mem::take(&mut handoff_files),
                                                            None,
                                                        );
                                                    }
                                                }
                                                let moved_locally = *probe_node
                                                    .shared
                                                    .reverse_last_move
                                                    .lock()
                                                    .expect("reverse_move")
                                                    != leave_reverse_move
                                                    || *probe_node
                                                        .shared
                                                        .reverse_last_pos
                                                        .lock()
                                                        .expect("reverse_pos")
                                                        != leave_reverse_pos;
                                                if probe_node.input_seat()
                                                    != Some(CursorSeat::Remote)
                                                    && crate::platform::cursor_baseline_epoch()
                                                        == leave_epoch
                                                    && !moved_locally
                                                {
                                                    let bounds = crate::platform::cached_virtual_desktop_bounds();
                                                    if probe_node
                                                        .park_target_cursor_after_leave_bounds(
                                                            Node::TARGET_PARK_ON_LEAVE,
                                                            bounds,
                                                        )
                                                        .is_none()
                                                    {
                                                        probe_node
                                                            .inset_target_cursor_after_leave_bounds(
                                                                bounds,
                                                            );
                                                    }
                                                }
                                            });
                                        } else {
                                            let bounds =
                                                crate::platform::cached_virtual_desktop_bounds();
                                            if node
                                                .park_target_cursor_after_leave_bounds(
                                                    Node::TARGET_PARK_ON_LEAVE,
                                                    bounds,
                                                )
                                                .is_none()
                                            {
                                                node.inset_target_cursor_after_leave_bounds(bounds);
                                            }
                                        }
                                    }
                                } else if probe_lmb {
                                    node.release_local_lmb();
                                }
                                if let Some(leave) = leave_opt {
                                    if let Ok(f) = leave.to_frame() {
                                        let l_len = (f.payload.len() + 12) as u64;
                                        if sess.send_bounded(f).await.is_ok() {
                                            node.shared.telemetry.record_input_tx(l_len);
                                        }
                                    }
                                }
                                if is_move {
                                    let (x, y) = client.sink().memory().cursor;
                                    let target_rect = client.sink().memory().target_monitor_rect;
                                    let mut sink = node.shared.input_sink.lock().expect("sink");
                                    sink.cursor = (x, y);
                                    sink.target_monitor_rect = target_rect;
                                    // The Move fast-path skips the full
                                    // memory clone, so the shared trace
                                    // would never see move-only sequences
                                    // (a session Enter+Move is exactly
                                    // that — Enter is engine-internal and
                                    // leaves no sink record). Append the
                                    // single record with the same bounded
                                    // ring accounting the memory observer
                                    // uses; a later full clone stays
                                    // consistent.
                                    if sink.applied.len() >= tetherly_core::INPUT_SINK_TRACE_MAX {
                                        sink.applied.pop_front();
                                    }
                                    sink.applied
                                        .push_back(tetherly_core::InputKind::Move { x, y });
                                } else if let Some(kind) = ev_kind_clone {
                                    if matches!(
                                        kind,
                                        InputKind::Button { .. }
                                            | InputKind::Wheel { .. }
                                            | InputKind::Key { .. }
                                    ) {
                                        let mem = client.sink().memory();
                                        let mut sink = node.shared.input_sink.lock().expect("sink");
                                        sink.sync_from_kind(
                                            mem.cursor,
                                            mem.buttons,
                                            &mem.keys_down,
                                            kind,
                                        );
                                    } else {
                                        *node.shared.input_sink.lock().expect("sink") =
                                            client.sink().memory().clone();
                                    }
                                } else {
                                    *node.shared.input_sink.lock().expect("sink") =
                                        client.sink().memory().clone();
                                }
                                node.screen_force_wake_squelch();
                                let new_seat = if client.focused() {
                                    CursorSeat::Remote
                                } else {
                                    CursorSeat::Local
                                };
                                if !is_move || Some(new_seat) != last_seat_synced {
                                    let old_seat = {
                                        let mut seat_guard =
                                            node.shared.input_seat.lock().expect("seat");
                                        let old = *seat_guard;
                                        if old != Some(new_seat) {
                                            *seat_guard = Some(new_seat);
                                        }
                                        old
                                    };
                                    last_seat_synced = Some(new_seat);
                                    if Some(new_seat) != old_seat {
                                        let seat_str =
                                            if client.focused() { "remote" } else { "local" };
                                        node.emit(UiEvent::input_seat_changed(
                                            seat_str,
                                            true,
                                            Some(sess.peer_id.to_string()),
                                        ));
                                    }
                                }
                            } else {
                                if probe_lmb {
                                    node.release_local_lmb();
                                }
                                // A rejected seq means a replayed or
                                // reordered frame arrived: log it so
                                // desyncs stay diagnosable instead of
                                // silently disappearing.
                                tracing::warn!(
                                    "input client rejected event (seq jump or invalid state)"
                                );
                                node.trace_input(
                                    "apply_reject",
                                    format!("seq={ev_seq} dropped={}", client.dropped()),
                                );
                            }
                        } else if let Err(e) = InputEvent::from_frame(&frame) {
                            tracing::warn!(%e, "input client: bad frame");
                        }
                    }
                    Err(e) => {
                        let err_s = e.to_string();
                        if err_s.contains("stream closed during header")
                            || err_s.contains("Connection reset")
                            || err_s.contains("Broken pipe")
                        {
                            tracing::info!("input client: peer session closed cleanly ({err_s})");
                        } else {
                            tracing::warn!(%e, "input client: session recv ended; closing");
                        }
                        node.trace_input(
                            "pump_exit",
                            format!("target pump recv error peer={peer_id}: {err_s}"),
                        );
                        break;
                    }
                }
            }
            // Remove our own handle from the per-peer task table if no newer
            // connection from the same peer has superseded it.
            let was_latest_gen = {
                let mut tasks = node
                    .shared
                    .input_client_task
                    .lock()
                    .expect("input_client_task");
                if tasks
                    .get(&peer_id)
                    .is_some_and(|(gen, _)| *gen == client_gen)
                {
                    tasks.remove(&peer_id);
                    true
                } else {
                    false
                }
            };
            if !was_latest_gen {
                return;
            }
            // Supersession guard (mirror of the server-side one): after a
            // takeover this node may already be the Controller with a live
            // roaming engine — the dying target-era session must not force
            // it back to Local.
            let still_current = match node
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel")
                .as_ref()
            {
                // A tunnel session exists: only the still-current target-era
                // session may run the teardown. After a takeover this node is
                // the Controller with a live roaming engine — the dying
                // target-era session must not force it back to Local.
                Some(s) => s.role == InputTunnelRole::Target && s.peer_id == peer_id.as_str(),
                // Bare input channel (no tunnel session): only tear down if
                // this peer actually owned focus / `input_peer` (an idle 3rd
                // peer disconnecting must not clear another peer's state).
                None => {
                    client.focused()
                        || node.shared.input_peer.lock().expect("input_peer").as_ref()
                            == Some(&peer_id)
                }
            };
            // Always release held buttons and modifier keys on the physical
            // sink when an inbound session closes, even if a reverse takeover
            // already promoted this node to Controller (`!still_current`).
            if last_target_rect.is_some() {
                client.sink_mut().set_target_monitor_rect(None);
            }
            client.release_all_inputs();
            if still_current {
                client.on_peer_gone();
                *node.shared.input_peer.lock().expect("input_peer") = None;
                *node.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
                *node.shared.input_sink.lock().expect("sink") = client.sink().memory().clone();
                node.reset_reverse_arming_state();
                node.emit(UiEvent::input_seat_changed("local", false, None));
            }
        });

        // Abort any previous inbound client task FROM THE SAME PEER: stacked
        // reconnects from one peer never race on `input_sink`, while idle
        // pre-armed channels from OTHER peers coexist peacefully.
        let mut guard = self
            .shared
            .input_client_task
            .lock()
            .expect("input_client_task");
        if let Some((_, old)) = guard.insert(peer_key, (client_gen, task)) {
            old.abort();
        }
        drop(guard);
    }
}
