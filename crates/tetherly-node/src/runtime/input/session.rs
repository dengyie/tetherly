// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime `session` handlers split from `runtime/input.rs`.

use super::*;

impl Node {
    /// True while a dedicated embedded remote-session outbound channel is attached.
    #[inline]
    pub(crate) fn remote_session_input_open_sync(&self) -> bool {
        self.shared
            .remote_session_input
            .lock()
            .expect("remote_session_input")
            .is_some()
    }

    /// Close and drop the dedicated embedded remote-session outbound channel
    /// without touching physical roaming state (`input_out`, `input_engine`,
    /// `active_input_tunnel`, or `input_hook_control`).
    pub(crate) fn close_remote_session_input(&self) {
        *self
            .shared
            .remote_session_input
            .lock()
            .expect("remote_session_input") = None;
    }

    /// Dial a dedicated `45719` input channel for an embedded remote desktop
    /// session (`embedded = true`), keeping `input_out` / `active_input_tunnel`
    /// reserved exclusively for physical edge roaming.
    pub(crate) async fn open_remote_session_input(
        &self,
        peer: &DeviceId,
    ) -> Result<(), tetherly_net::NetError> {
        {
            let mut slot = self
                .shared
                .remote_session_input
                .lock()
                .expect("remote_session_input");
            if let Some(ch) = slot.as_mut() {
                if &ch.peer_id == peer {
                    let seq = ch.next_seq;
                    ch.next_seq = ch.next_seq.saturating_add(1);
                    if let Ok(frame) = InputEvent::clip_hint(seq).to_frame() {
                        if !matches!(
                            ch.tx.try_send(frame),
                            Err(mpsc::error::TrySendError::Closed(_))
                        ) {
                            return Ok(());
                        }
                    }
                }
                *slot = None;
            }
        }

        let port = {
            let live = self.shared.live.lock().expect("live");
            let p = live
                .get(peer)
                .ok_or(tetherly_net::NetError::InputRequiresTrust)?;
            match p.path {
                tetherly_core::PathKind::Relay => p.input_port.unwrap_or(0),
                _ => p.input_port.ok_or(tetherly_net::NetError::Handshake)?,
            }
        };
        let (stream, addr) = self
            .dial_channel_stream(peer, tetherly_net::relay::RelayChannel::Input, port)
            .await?;
        stream.configure_low_latency_input();
        let mut cfg = self.session_config_inner(true);
        cfg.pin = None;
        cfg.handshake_timeout = super::RECONNECT_CONNECT_TIMEOUT;
        let sess = match dial_session(stream, addr, &cfg).await {
            Ok(s) => s,
            Err(e) => {
                self.shared.telemetry.record_handshake_failed();
                return Err(e);
            }
        };
        self.admit_channel(&sess, Some(peer), "input")?;
        self.attach_remote_session_input(sess, addr);
        Ok(())
    }

    /// Spawn the outbound pump for an embedded remote desktop session's
    /// dedicated `45719` channel.
    pub(crate) fn attach_remote_session_input(&self, mut sess: ActiveSession, addr: SocketAddr) {
        let peer_id = sess.peer_id.clone();
        let (tx, mut rx) = mpsc::channel::<InnerFrame>(SESSION_QUEUE_DEPTH);
        let gen_id = INPUT_CHANNEL_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        *self
            .shared
            .remote_session_input
            .lock()
            .expect("remote_session_input") = Some(RemoteSessionInputChannel {
            gen_id,
            peer_id: peer_id.clone(),
            peer_addr: addr,
            tx,
            next_seq: 1,
            rem_x: tetherly_core::SCREEN_UNITS / 2,
            rem_y: tetherly_core::SCREEN_UNITS / 2,
            wheel_rem_x: 0.0,
            wheel_rem_y: 0.0,
        });

        let mut stop = self.shared.shutdown.subscribe();
        let node = self.clone_handle();
        let mut fine_ok = node.peer_supports_fine_input(&peer_id);
        let mut fine_probe_at = std::time::Instant::now();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() {
                            break;
                        }
                    }
                    outbound = rx.recv() => {
                        match outbound {
                            Some(mut frame) => {
                                if frame.ty == tetherly_core::TYPE_INPUT_MOVE_FINE && !fine_ok {
                                    if fine_probe_at.elapsed() >= std::time::Duration::from_secs(1) {
                                        fine_probe_at = std::time::Instant::now();
                                        fine_ok = node.peer_supports_fine_input(&peer_id);
                                    }
                                    if !fine_ok {
                                        frame = tetherly_core::legacy_compat_frame(frame);
                                    }
                                }
                                let f_len = (frame.payload.len() + 12) as u64;
                                if sess.send_bounded(frame).await.is_err() {
                                    tracing::warn!(peer = %peer_id, "remote session input pump: peer send failed; closing");
                                    break;
                                }
                                node.shared.telemetry.record_input_tx(f_len);
                            }
                            None => break,
                        }
                    }
                    inbound = sess.recv_inner() => {
                        match inbound {
                            Ok(frame) => {
                                let f_len = (frame.payload.len() + 12) as u64;
                                node.shared.telemetry.record_input_rx(f_len);
                            }
                            Err(e) => {
                                tracing::debug!(peer = %peer_id, %e, "remote session input pump: session recv ended");
                                break;
                            }
                        }
                    }
                }
            }
            let cleared = {
                let mut slot = node
                    .shared
                    .remote_session_input
                    .lock()
                    .expect("remote_session_input");
                if slot.as_ref().is_some_and(|c| c.gen_id == gen_id) {
                    *slot = None;
                    true
                } else {
                    false
                }
            };
            if cleared && !*node.shared.shutdown.subscribe().borrow() {
                let still_embedded_ctrl = node
                    .shared
                    .remote_session
                    .lock()
                    .expect("remote_session")
                    .as_ref()
                    .is_some_and(|s| {
                        s.embedded
                            && s.state.role == InputTunnelRole::SessionController
                            && s.state.peer_id == peer_id.as_str()
                    });
                if still_embedded_ctrl {
                    node.set_screen_last_error("remote input channel closed");
                }
            }
        });
    }

    /// Reserve and send an ordered batch of `InputEvent`s on `tx` in bounded
    /// slices (`<= 64` frames), shedding `Move` frames under queue pressure so
    /// key/button events are prioritized and large Unicode batches do not
    /// overflow `try_reserve_many`. Updates `last_sent_seq` with the highest
    /// sequence number actually pushed to `tx`.
    fn send_remote_session_frames(
        tx: &mpsc::Sender<InnerFrame>,
        events: &[InputEvent],
        last_sent_seq: &mut Option<u64>,
    ) -> Result<(), CoreError> {
        const CHUNK_MAX: usize = 64;
        if events.is_empty() {
            return Ok(());
        }
        let mut frames = std::collections::VecDeque::with_capacity(events.len());
        let mut prev_was_enter = false;
        for ev in events {
            let is_sheddable_move =
                matches!(ev.kind, tetherly_core::InputKind::Move { .. }) && !prev_was_enter;
            prev_was_enter = matches!(ev.kind, tetherly_core::InputKind::Enter);
            frames.push_back((is_sheddable_move, ev.seq, ev.to_frame()?));
        }
        while !frames.is_empty() {
            let chunk_len = frames.len().min(CHUNK_MAX);
            let essential = frames
                .iter()
                .take(chunk_len)
                .filter(|(mv, _, _)| !*mv)
                .count();
            let reserved = match tx.try_reserve_many(chunk_len) {
                Ok(p) => Ok((p, false)),
                Err(mpsc::error::TrySendError::Full(())) if essential < chunk_len => {
                    if essential == 0 {
                        frames.drain(..chunk_len);
                        continue;
                    }
                    tx.try_reserve_many(essential).map(|p| (p, true))
                }
                Err(e) => Err(e),
            };
            match reserved {
                Ok((mut permits, shed_moves)) => {
                    for (mv, seq, frame) in frames.drain(..chunk_len) {
                        if shed_moves && mv {
                            continue;
                        }
                        if let Some(p) = permits.next() {
                            p.send(frame);
                            *last_sent_seq = Some(seq);
                        }
                    }
                }
                Err(mpsc::error::TrySendError::Full(())) => {
                    return Err(CoreError::Json("input queue full; peer too slow".into()));
                }
                Err(mpsc::error::TrySendError::Closed(())) => {
                    return Err(CoreError::Json("input channel closed".into()));
                }
            }
        }
        Ok(())
    }

    /// Send initial `[Enter, Move(center)]` over the dedicated embedded RD
    /// channel without touching physical roaming state.
    pub(crate) fn send_remote_session_enter(&self) -> Result<(), CoreError> {
        let mut slot = self
            .shared
            .remote_session_input
            .lock()
            .expect("remote_session_input");
        let ch = slot
            .as_mut()
            .ok_or_else(|| CoreError::Json("input channel closed".into()))?;
        let cx = tetherly_core::SCREEN_UNITS / 2;
        let cy = tetherly_core::SCREEN_UNITS / 2;
        let s1 = ch.next_seq;
        let s2 = s1.saturating_add(1);
        let events = [InputEvent::enter(s1), InputEvent::move_to(s2, cx, cy)];
        let mut last_sent_seq = None;
        match Self::send_remote_session_frames(&ch.tx, &events, &mut last_sent_seq) {
            Ok(()) => {
                ch.rem_x = cx;
                ch.rem_y = cy;
                ch.next_seq = s2.saturating_add(1);
                Ok(())
            }
            Err(e) => {
                if let Some(sent_seq) = last_sent_seq {
                    ch.next_seq = sent_seq.saturating_add(1);
                }
                if ch.tx.is_closed() {
                    *slot = None;
                }
                Err(e)
            }
        }
    }

    /// Translate WebView DOM `RemoteInputItem`s into wire frames on the
    /// dedicated embedded RD channel without touching `input_engine` or
    /// physical roaming's `input_out`.
    pub(crate) fn send_remote_session_input_items(
        &self,
        events: &[tetherly_api::RemoteInputItem],
    ) -> Result<u32, CoreError> {
        let has_text = events
            .iter()
            .any(|item| matches!(item, tetherly_api::RemoteInputItem::Text { .. }));
        if has_text {
            let peer_dev_id = {
                let slot = self
                    .shared
                    .remote_session_input
                    .lock()
                    .expect("remote_session_input");
                slot.as_ref()
                    .map(|ch| ch.peer_id.clone())
                    .ok_or_else(|| CoreError::Json("input channel closed".into()))?
            };
            if !self.peer_has_cap(&peer_dev_id, tetherly_core::INPUT_UNICODE_CAP) {
                return Err(CoreError::InvalidPayload(
                    "remote peer does not support Unicode text input".into(),
                ));
            }
        }
        let mut normalized_texts = Vec::new();
        for item in events {
            match item {
                tetherly_api::RemoteInputItem::Text { text } => {
                    normalized_texts.push(Self::validate_remote_text(text)?);
                }
                tetherly_api::RemoteInputItem::Touch { action, .. }
                    if *action > tetherly_core::TOUCH_ACTION_CANCEL =>
                {
                    return Err(CoreError::InvalidPayload(format!(
                        "invalid touch action {action}"
                    )));
                }
                tetherly_api::RemoteInputItem::DeviceAction { action }
                    if !(1..=tetherly_core::DEVICE_ACTION_MAX).contains(action) =>
                {
                    return Err(CoreError::InvalidPayload(format!(
                        "invalid device action {action}"
                    )));
                }
                _ => {}
            }
        }
        let keymap = self.resolve_remote_session_keymap();
        let wheel_speed = self.policy_wheel_speed();

        let mut slot = self
            .shared
            .remote_session_input
            .lock()
            .expect("remote_session_input");
        let ch = slot
            .as_mut()
            .ok_or_else(|| CoreError::Json("input channel closed".into()))?;
        let mut next_seq = ch.next_seq;
        let mut rem_x = ch.rem_x;
        let mut rem_y = ch.rem_y;
        let mut wheel_rem_x = ch.wheel_rem_x;
        let mut wheel_rem_y = ch.wheel_rem_y;
        let mut text_iter = normalized_texts.into_iter();
        let mut out = Vec::with_capacity(events.len() + 2);
        for item in events {
            match item {
                tetherly_api::RemoteInputItem::Move { x, y } => {
                    let cx = (*x).clamp(0, tetherly_core::SCREEN_UNITS);
                    let cy = (*y).clamp(0, tetherly_core::SCREEN_UNITS);
                    rem_x = cx;
                    rem_y = cy;
                    out.push(InputEvent::move_to(next_seq, cx, cy));
                    next_seq = next_seq.saturating_add(1);
                }
                tetherly_api::RemoteInputItem::Button { mask, down } => {
                    out.push(InputEvent::button(next_seq, *mask, *down));
                    next_seq = next_seq.saturating_add(1);
                }
                tetherly_api::RemoteInputItem::Wheel { dx, dy } => {
                    let sdx = Self::scale_remote_wheel_with_rem(*dx, wheel_speed, &mut wheel_rem_x);
                    let sdy = Self::scale_remote_wheel_with_rem(*dy, wheel_speed, &mut wheel_rem_y);
                    if sdx != 0 || sdy != 0 {
                        out.push(InputEvent::wheel(next_seq, sdx, sdy));
                        next_seq = next_seq.saturating_add(1);
                    }
                }
                tetherly_api::RemoteInputItem::Key { code, down, mods } => {
                    let remapped = keymap.remap_vk(*code);
                    out.push(InputEvent::key(
                        next_seq,
                        remapped,
                        *down,
                        mods.unwrap_or(0),
                    ));
                    next_seq = next_seq.saturating_add(1);
                }
                tetherly_api::RemoteInputItem::Text { .. } => {
                    if let Some(norm) = text_iter.next() {
                        for ch_val in norm.chars() {
                            out.push(InputEvent::unicode(next_seq, ch_val as u32));
                            next_seq = next_seq.saturating_add(1);
                        }
                    }
                }
                tetherly_api::RemoteInputItem::ReleaseAll => {
                    wheel_rem_x = 0.0;
                    wheel_rem_y = 0.0;
                    let s1 = next_seq;
                    let s2 = s1.saturating_add(1);
                    let s3 = s2.saturating_add(1);
                    next_seq = s3.saturating_add(1);
                    out.push(InputEvent::leave(s1));
                    out.push(InputEvent::enter(s2));
                    out.push(InputEvent::move_to(s3, rem_x, rem_y));
                }
                tetherly_api::RemoteInputItem::Touch {
                    pointer_id,
                    action,
                    x,
                    y,
                    pressure,
                } => {
                    let p = pressure.unwrap_or(if *action <= 1 { 65535 } else { 0 });
                    out.push(InputEvent {
                        seq: next_seq,
                        kind: InputKind::Touch {
                            pointer_id: *pointer_id,
                            action: *action,
                            x: (*x).clamp(0, tetherly_core::SCREEN_UNITS),
                            y: (*y).clamp(0, tetherly_core::SCREEN_UNITS),
                            pressure: p,
                        },
                    });
                    next_seq = next_seq.saturating_add(1);
                }
                tetherly_api::RemoteInputItem::DeviceAction { action } => {
                    out.push(InputEvent {
                        seq: next_seq,
                        kind: InputKind::DeviceAction { action: *action },
                    });
                    next_seq = next_seq.saturating_add(1);
                }
            }
        }
        let mut last_sent_seq = None;
        let res = self.send_remote_session_frames_outer(&out, &mut last_sent_seq, &mut slot);
        if res.is_ok() {
            if let Some(ch) = slot.as_mut() {
                ch.next_seq = next_seq;
                ch.rem_x = rem_x;
                ch.rem_y = rem_y;
                ch.wheel_rem_x = wheel_rem_x;
                ch.wheel_rem_y = wheel_rem_y;
            }
        }
        res
    }

    fn send_remote_session_frames_outer(
        &self,
        out: &[InputEvent],
        last_sent_seq: &mut Option<u64>,
        slot: &mut Option<RemoteSessionInputChannel>,
    ) -> Result<u32, CoreError> {
        let count = out.len() as u32;
        let Some(ch) = slot.as_mut() else {
            return Err(CoreError::Json("input channel closed".into()));
        };
        match Self::send_remote_session_frames(&ch.tx, out, last_sent_seq) {
            Ok(()) => {
                if let Some(last) = out.last() {
                    ch.next_seq = last.seq.saturating_add(1);
                }
                Ok(count)
            }
            Err(e) => {
                if let Some(sent_seq) = *last_sent_seq {
                    ch.next_seq = sent_seq.saturating_add(1);
                }
                if ch.tx.is_closed() {
                    *slot = None;
                }
                Err(e)
            }
        }
    }

    /// Send a single low-level `InputKind` event (such as `Touch` or
    /// `DeviceAction`) over the dedicated embedded / reverse-mirror `45719` channel.
    pub(crate) fn send_remote_session_raw_event(&self, kind: InputKind) -> Result<(), CoreError> {
        let mut slot = self
            .shared
            .remote_session_input
            .lock()
            .expect("remote_session_input");
        let seq = slot
            .as_ref()
            .ok_or_else(|| CoreError::Json("input channel closed".into()))?
            .next_seq;
        let ev = InputEvent { seq, kind };
        let mut last_sent_seq = None;
        self.send_remote_session_frames_outer(&[ev], &mut last_sent_seq, &mut slot)?;
        Ok(())
    }

    /// Target side: enter Session mode. A single permanent Enter puts the
    /// client in focus and parks the cursor at the host screen center; the
    /// controller's first Move frame re-places it inside the session window.
    /// Nothing here touches edge state — Session mode has no boundaries.
    pub fn enter_session(&self) {
        if self.is_embedded_remote_session() {
            // Embedded UI remote desktop sends its permanent Enter strictly
            // over `remote_session_input` and never touches `input_engine`,
            // `input_out`, `input_seat`, or local capture hooks.
            if let Err(e) = self.send_remote_session_enter() {
                warn!(%e, "embedded remote session: failed to send Enter frames");
            }
            return;
        }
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
            sink.cursor = (
                Self::px_to_screen_units(w / 2, w.max(1) as u32),
                Self::px_to_screen_units(h / 2, h.max(1) as u32),
            );
        }
        *self.shared.rd_wheel_rem.lock().expect("rd_wheel_rem") = (0.0, 0.0);
        *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Remote);
        self.emit(UiEvent::input_seat_changed("remote", true, None));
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
            let mut sink = self.shared.input_sink.lock().expect("input sink");
            sink.buttons = 0;
            sink.keys_down.clear();
            sink.set_target_monitor_rect(None);
        }
        if let Some(real) = &self.shared.input_real_sink {
            if let Ok(mut sink) = real.lock() {
                sink.set_target_monitor_rect(None);
            }
        }
        *self
            .shared
            .screen_active_display_rect
            .lock()
            .expect("active_display_rect") = None;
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

        let policy = self.input_policy();
        let profile = self.peer_profile(peer);

        let (width, height) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            (layout.display.width, layout.display.height)
        };

        // Branch on ADR-140 reverse PushMirror (phone → desktop): desktop becomes
        // the viewer/controller (`SessionController`, `embedded = true`) and
        // authorizes the phone to reverse-dial 45720 (`screenrole=source`) and
        // 45719 (`inputrole=target`).
        if frame.effective_direction() == tetherly_core::RemoteSessionDirection::PushMirror {
            let allow_control = frame.allow_control.unwrap_or(true);
            let pre_reject = if self.remote_session_active() {
                Some(RemoteSessionRejectReason::Busy)
            } else if !policy.enabled || !policy.is_peer_eligible(&profile) {
                Some(RemoteSessionRejectReason::PolicyDisabled)
            } else {
                None
            };
            if let Some(reason) = pre_reject {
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
                    "reverse_mirror_rejected",
                    Some(peer_str.clone()),
                    format!(
                        "Rejected push mirror request from {}: {}",
                        peer_str,
                        reason.as_str()
                    ),
                    false,
                );
                return;
            }

            let mirror_w = frame.screen_width.unwrap_or(0).max(1);
            let mirror_h = frame.screen_height.unwrap_or(0).max(1);
            let mut sm = RemoteSessionStateMachine::new();
            let _ = sm.request_received();
            let _ = sm.accepted();
            let state = ActiveRemoteSessionState {
                session_id: frame.session_id.clone(),
                peer_id: peer_str.clone(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::PushMirror,
                allow_control,
                screen_width: mirror_w,
                screen_height: mirror_h,
                started_at_ms: now_ms,
                last_activity_ms: now_ms,
            };
            let accepted = {
                let mut guard = self.shared.remote_session.lock().expect("remote_session");
                if guard.is_some() {
                    false
                } else {
                    *guard = Some(RemoteSessionState {
                        state,
                        machine: sm,
                        embedded: true,
                    });
                    true
                }
            };
            if !accepted {
                let resp = RemoteSessionRespFrame {
                    session_id: frame.session_id.clone(),
                    accepted: false,
                    reject_reason: Some(RemoteSessionRejectReason::Busy.as_str().to_string()),
                    screen_width: 0,
                    screen_height: 0,
                    keymap_profile: None,
                    timestamp_ms: now_ms,
                };
                if let Ok(inner) = resp.to_frame() {
                    let _ = self.send_to(peer, inner).await;
                }
                return;
            }

            self.shared
                .screen_embedded_viewer
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.screen_set_playout_mode(tetherly_core::ScreenPlayoutMode::ZeroLatency);
            self.clear_viewer_frame_buffers();
            let keymap = frame
                .keymap_profile
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "identity".to_string());
            *self.shared.remote_session_keymap.lock().expect("rs_keymap") = Some(keymap);
            self.authorize_reverse_mirror(peer.clone(), frame.session_id.clone(), allow_control);

            let resp = RemoteSessionRespFrame {
                session_id: frame.session_id.clone(),
                accepted: true,
                reject_reason: None,
                screen_width: width,
                screen_height: height,
                keymap_profile: Some("identity".to_string()),
                timestamp_ms: now_ms,
            };
            let send_ok = match resp.to_frame() {
                Ok(inner) => self.send_to(peer, inner).await.is_ok(),
                Err(_) => false,
            };
            if !send_ok {
                *self.shared.remote_session.lock().expect("remote_session") = None;
                *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
                self.clear_reverse_mirror(Some(&frame.session_id));
                self.reset_embedded_session_flags();
                return;
            }
            let peer_platform = self
                .peer_platform_by_str(&peer_str)
                .unwrap_or_else(|| "unknown".to_string());
            self.emit(UiEvent::RemoteMirrorRequested {
                session_id: frame.session_id.clone(),
                peer_id: peer_str.clone(),
                peer_name: alias.clone(),
                peer_platform,
                allow_control,
                screen_width: mirror_w,
                screen_height: mirror_h,
                timestamp_ms: now_ms,
            });
            self.emit(UiEvent::input_tunnel_session_started(
                &frame.session_id,
                &peer_str,
                &alias,
                "session_controller",
                Some(mirror_w),
                Some(mirror_h),
                now_ms,
            ));
            self.emit(UiEvent::Status {
                message: format!("收到手机投屏请求：{alias}"),
            });
            self.record_audit(
                AuditCategory::Security,
                AuditSeverity::Notice,
                "reverse_mirror_accepted",
                Some(peer_str.clone()),
                format!(
                    "Accepted push mirror {} from {} (allow_control={})",
                    frame.session_id, peer_str, allow_control
                ),
                true,
            );
            self.spawn_session_heartbeat(&frame.session_id);
            return;
        }

        // Single-session invariant: Busy while this node is already hosting
        // (or negotiating) a remote session, regardless of requester.
        let state = ActiveRemoteSessionState {
            session_id: frame.session_id.clone(),
            peer_id: peer_str.clone(),
            role: InputTunnelRole::SessionTarget,
            direction: tetherly_core::RemoteSessionDirection::Standard,
            allow_control: true,
            screen_width: width,
            screen_height: height,
            started_at_ms: now_ms,
            last_activity_ms: now_ms,
        };
        let mut sm = RemoteSessionStateMachine::new();
        let _ = sm.request_received();
        let _ = sm.accepted();

        // Allow the same peer to seamlessly switch from phone mirroring (PushMirror /
        // PullMirror) into controlling this desktop (`Standard`), rather than failing with
        // Busy when the mirror teardown frame races or the user taps directly. Different
        // peers still receive Busy.
        let same_peer_mirror = {
            let guard = self.shared.remote_session.lock().expect("remote_session");
            guard.as_ref().and_then(|s| {
                let is_mirror = matches!(
                    s.state.direction,
                    tetherly_core::RemoteSessionDirection::PushMirror
                        | tetherly_core::RemoteSessionDirection::PullMirror
                );
                (s.state.peer_id == peer_str && is_mirror).then(|| s.state.clone())
            })
        };

        // Pre-check before evicting any active roaming tunnel or mirror so a rejected
        // request (Busy / PolicyDisabled) never disturbs an ongoing session.
        let pre_reject_reason = if self.remote_session_active() && same_peer_mirror.is_none() {
            Some(RemoteSessionRejectReason::Busy)
        } else if !policy.enabled
            || !policy.allow_inbound_control
            || !policy.is_peer_eligible(&profile)
        {
            Some(RemoteSessionRejectReason::PolicyDisabled)
        } else {
            None
        };
        if let Some(reason) = pre_reject_reason {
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
            return;
        }

        if let Some(mirror_state) = same_peer_mirror {
            let cleared = {
                let mut guard = self.shared.remote_session.lock().expect("remote_session");
                if guard
                    .as_ref()
                    .is_some_and(|s| s.state.session_id == mirror_state.session_id)
                {
                    *guard = None;
                    true
                } else {
                    false
                }
            };
            if cleared {
                *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
                self.clear_reverse_mirror(Some(&mirror_state.session_id));
                self.reset_embedded_session_flags();
                self.close_remote_session_input();
                let _ = self.screen_stop().await;
                self.emit(UiEvent::input_tunnel_session_closed(
                    &mirror_state.session_id,
                    &mirror_state.peer_id,
                    &alias,
                    "superseded by remote control request",
                    now_ms,
                ));
                self.record_audit(
                    AuditCategory::Security,
                    AuditSeverity::Notice,
                    "reverse_mirror_superseded",
                    Some(peer_str.clone()),
                    format!(
                        "Superseded active mirror {} from {} for incoming remote control {}",
                        mirror_state.session_id, peer_str, frame.session_id
                    ),
                    true,
                );
            }
        }

        // Evict any existing roaming tunnel (Controller OR 3rd-peer Target) BEFORE
        // accepting SessionTarget, flushing held keys on any evicted Target.
        if self.active_tunnel_role() == Some(InputTunnelRole::Controller)
            || self.input_engine_seat() == CursorSeat::Remote
        {
            let _ = self.input_stop().await;
        }
        if self.active_tunnel_role() == Some(InputTunnelRole::Target) {
            let roaming_target_peer = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel")
                .as_ref()
                .and_then(|s| DeviceId::parse(&s.peer_id).ok());
            let _ = self
                .input_tunnel_release(Some("remote session taking over"))
                .await;
            if let Some(tp) = roaming_target_peer {
                if tp != *peer {
                    self.exit_session_for_peer(Some(&tp));
                }
            }
        }

        let (accept, reject_reason) = {
            let mut guard = self.shared.remote_session.lock().expect("remote_session");
            if guard.is_some() {
                (false, Some(RemoteSessionRejectReason::Busy))
            } else if !policy.enabled
                || !policy.allow_inbound_control
                || !policy.is_peer_eligible(&profile)
            {
                (false, Some(RemoteSessionRejectReason::PolicyDisabled))
            } else {
                if !matches!(
                    self.screen_state(),
                    ScreenState::Allowed | ScreenState::Streaming
                ) {
                    // ADR-138 §2.4: auto-allow for an accepted session, marked
                    // session-scoped so teardown revokes it.
                    self.shared
                        .screen_engine
                        .lock()
                        .expect("screen")
                        .on_peer_connected();
                    self.screen_allow();
                    self.shared
                        .remote_session_auto_allowed
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                *guard = Some(RemoteSessionState {
                    state: state.clone(),
                    machine: sm,
                    embedded: false,
                });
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
        let send_ok = match resp.to_frame() {
            Ok(inner) => self.send_to(peer, inner).await.is_ok(),
            Err(_) => false,
        };
        if !send_ok {
            warn!(peer = %peer, session_id = %frame.session_id, "failed to send remote session accept resp; rolling back");
            {
                let mut guard = self.shared.remote_session.lock().expect("remote_session");
                if guard
                    .as_ref()
                    .is_some_and(|s| s.state.session_id == frame.session_id)
                {
                    *guard = None;
                }
            }
            *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
            self.reset_embedded_session_flags();
            if self
                .shared
                .remote_session_auto_allowed
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                self.shared.screen_engine.lock().expect("screen").revoke();
                let st = self.screen_state();
                let allowed = matches!(st, ScreenState::Allowed | ScreenState::Streaming);
                let sp = self
                    .shared
                    .screen_peer
                    .lock()
                    .expect("screen_peer")
                    .as_ref()
                    .map(|p| p.to_string());
                self.emit(UiEvent::screen_state_changed(st.as_str(), allowed, sp));
            }
            self.exit_session_for_peer(Some(peer));
            return;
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
            *self.shared.rd_wheel_rem.lock().expect("rd_wheel_rem") = (0.0, 0.0);
            self.reset_embedded_session_flags();
            if state.embedded {
                self.close_remote_session_input();
            }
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
        // Session-scoped keymap: both embedded and native-viewer sessions
        // initialize `remote_session_keymap` from the host's suggested preset
        // (or platform-pair auto-detection), cleared on close. Embedded sessions
        // keep this scoped to `remote_session_keymap` and never alter physical
        // roaming keymaps.
        let initial_keymap = match frame.keymap_profile.as_deref().map(str::trim) {
            Some(profile) if profile.eq_ignore_ascii_case("auto") => {
                self.auto_remote_session_keymap_for_peer(&peer_str)
            }
            Some(profile) => tetherly_core::KeyMapProfile::from_preset(profile)
                .map(|p| p.name)
                .or_else(|| self.auto_remote_session_keymap_for_peer(&peer_str)),
            None => self.auto_remote_session_keymap_for_peer(&peer_str),
        };
        *self.shared.remote_session_keymap.lock().expect("rs_keymap") = initial_keymap;
        if !state.embedded {
            self.enter_session();
            {
                let mut guard = self.shared.remote_session.lock().expect("remote_session");
                if let Some(s) = guard.as_mut() {
                    if s.state.session_id == frame.session_id {
                        let _ = s.machine.input_enabled();
                    }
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
        } else if self.remote_session_input_open_sync() {
            // Backwards compatibility when a caller/test pre-opened 45719 before resp arrived.
            if self.send_remote_session_enter().is_ok() {
                let mut guard = self.shared.remote_session.lock().expect("remote_session");
                if let Some(s) = guard.as_mut() {
                    if s.state.session_id == frame.session_id {
                        let _ = s.machine.input_enabled();
                    }
                }
                drop(guard);
                self.record_audit(
                    AuditCategory::Security,
                    AuditSeverity::Notice,
                    "remote_session_controlling",
                    Some(peer_str.clone()),
                    format!("Remote session {} entered Controlling", frame.session_id),
                    true,
                );
            }
        }
        // Otherwise (`embedded == true` and 45719 is not open yet): stay in
        // `RemoteSessionPhase::Streaming`; `remote_session_start_with_options`
        // opens `remote_session_input`, sends Enter, and advances to `Controlling`.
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
        *self.shared.rd_wheel_rem.lock().expect("rd_wheel_rem") = (0.0, 0.0);
        self.clear_reverse_mirror(Some(&state.session_id));
        self.reset_embedded_session_flags();
        let clean_reason = InputTunnelValidator::sanitize_reason(&frame.reason);
        if clean_reason == "operator"
            || clean_reason.starts_with("operator ")
            || clean_reason == "user disconnected"
        {
            self.clear_screen_last_error();
        }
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
            .swap(false, std::sync::atomic::Ordering::AcqRel)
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
        } else if state.embedded {
            // Embedded controller side: drop only the RD screen + RD input
            // channels so active physical roaming stays untouched.
            self.screen_stop().await.ok();
            self.close_remote_session_input();
        } else {
            // Legacy full-grab controller side: drop both the screen and input channels with the session.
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
            *self.shared.rd_wheel_rem.lock().expect("rd_wheel_rem") = (0.0, 0.0);
            self.clear_reverse_mirror(Some(&s.session_id));
            if s.peer_id == "airplay" {
                self.shared.airplay.stop();
            }
            self.reset_embedded_session_flags();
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
            } else if s.embedded {
                self.close_remote_session_input();
                let node = self.clone_handle();
                tokio::spawn(async move {
                    let _ = node.screen_stop().await;
                });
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
