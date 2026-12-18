// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime `server_pump` handlers split from `runtime/input.rs`.

use super::*;

impl Node {
    pub(crate) fn send_input_events(
        &self,
        events: Vec<InputEvent>,
        source: &'static str,
    ) -> Result<(), CoreError> {
        self.send_input_events_raw(events, source, true)
    }

    pub(crate) fn send_input_events_raw(
        &self,
        events: Vec<InputEvent>,
        source: &'static str,
        notify_drag: bool,
    ) -> Result<(), CoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let now_ms = self.shared.clock.unix_ms();
        let prev_ms = self
            .shared
            .input_tx_last_activity_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        let has_non_move = events
            .iter()
            .any(|ev| !matches!(ev.kind, tetherly_core::InputKind::Move { .. }));
        if has_non_move || now_ms.saturating_sub(prev_ms) >= 250 {
            self.shared
                .input_tx_last_activity_ms
                .store(now_ms, std::sync::atomic::Ordering::Relaxed);
            if let Ok(mut guard) = self.shared.active_input_tunnel.lock() {
                if let Some(ref mut session) = *guard {
                    session.last_activity_ms = now_ms;
                }
            }
        }
        if notify_drag {
            for ev in &events {
                match ev.kind {
                    tetherly_core::InputKind::Enter => self.drag_handoff_on_enter(),
                    tetherly_core::InputKind::Leave => self.drag_handoff_on_return(),
                    _ => {}
                }
            }
        }
        for (idx, ev) in events.iter().enumerate() {
            match &ev.kind {
                tetherly_core::InputKind::Enter => {
                    if let Some(tetherly_core::InputEvent {
                        kind: tetherly_core::InputKind::Move { x, y },
                        ..
                    }) = events.get(idx + 1)
                    {
                        tracing::info!(source, rem_x = x, rem_y = y, "push: enter+move");
                        self.trace_input("push_enter", format!("rem=({x},{y}) src={source}"));
                    } else {
                        tracing::info!(source, "push: enter");
                        self.trace_input("push_enter", format!("no move src={source}"));
                    }
                }
                tetherly_core::InputKind::Move { x, y }
                    if *y == tetherly_core::SCREEN_UNITS && idx == 0 =>
                {
                    tracing::debug!(
                        source,
                        rem_x = x,
                        seq = ev.seq,
                        "push: lone edge-clamp move"
                    );
                    self.trace_input(
                        "push_clamp",
                        format!("rem_x={x} seq={} src={source}", ev.seq),
                    );
                }
                _ => {}
            }
        }
        let tx_opt = self
            .shared
            .input_out
            .lock()
            .expect("input_out")
            .as_ref()
            .map(|(_, tx)| tx.clone());
        if let Some(tx) = tx_opt {
            if let [ev] = events.as_slice() {
                let is_mv = matches!(ev.kind, tetherly_core::InputKind::Move { .. });
                let is_release = matches!(
                    ev.kind,
                    tetherly_core::InputKind::Button { down: false, .. }
                        | tetherly_core::InputKind::Key { down: false, .. }
                        | tetherly_core::InputKind::Leave
                );
                let mut frame = ev.to_frame()?;
                let mut retry = 0u8;
                loop {
                    match tx.try_send(frame) {
                        Ok(()) => return Ok(()),
                        Err(mpsc::error::TrySendError::Full(returned)) => {
                            if is_mv {
                                return Ok(());
                            }
                            if is_release && retry < 8 {
                                frame = returned;
                                retry += 1;
                                if retry <= 2 {
                                    std::thread::yield_now();
                                } else {
                                    std::thread::sleep(std::time::Duration::from_millis(1));
                                }
                                continue;
                            }
                            return Err(CoreError::Json("input queue full; peer too slow".into()));
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
            } else {
                // All-or-nothing: reserve every slot before sending any frame, so
                // queue pressure can never deliver a key-down without its key-up
                // (or an Enter without its Move). Moves are the only frames shed
                // to make the rest fit; order is preserved either way. A Move
                // immediately following Enter is never shed.
                let mut prev_was_enter = false;
                let frames = events
                    .iter()
                    .map(|ev| {
                        let sheddable = matches!(ev.kind, tetherly_core::InputKind::Move { .. })
                            && !prev_was_enter;
                        prev_was_enter = matches!(ev.kind, tetherly_core::InputKind::Enter);
                        Ok((sheddable, ev.to_frame()?))
                    })
                    .collect::<Result<Vec<_>, CoreError>>()?;
                let has_release = events.iter().any(|ev| {
                    matches!(
                        ev.kind,
                        tetherly_core::InputKind::Button { down: false, .. }
                            | tetherly_core::InputKind::Key { down: false, .. }
                            | tetherly_core::InputKind::Leave
                    )
                });
                let essential = frames.iter().filter(|(shed, _)| !shed).count();
                if essential == 0 {
                    match tx.try_reserve_many(frames.len()) {
                        Ok(mut permits) => {
                            for (_, frame) in frames {
                                if let Some(p) = permits.next() {
                                    p.send(frame);
                                }
                            }
                            return Ok(());
                        }
                        Err(mpsc::error::TrySendError::Full(())) => return Ok(()),
                        Err(mpsc::error::TrySendError::Closed(())) => {}
                    }
                } else {
                    let mut retry = 0u8;
                    loop {
                        let reserved = match tx.try_reserve_many(frames.len()) {
                            Ok(p) => Ok((p, false)),
                            Err(mpsc::error::TrySendError::Full(()))
                                if essential < frames.len() =>
                            {
                                tx.try_reserve_many(essential).map(|p| (p, true))
                            }
                            Err(e) => Err(e),
                        };
                        match reserved {
                            Ok((mut permits, shed_moves)) => {
                                for (shed, frame) in frames {
                                    if shed_moves && shed {
                                        continue;
                                    }
                                    if let Some(p) = permits.next() {
                                        p.send(frame);
                                    }
                                }
                                return Ok(());
                            }
                            Err(mpsc::error::TrySendError::Full(())) => {
                                if has_release && tx.max_capacity() >= essential && retry < 8 {
                                    retry += 1;
                                    if retry <= 2 {
                                        std::thread::yield_now();
                                    } else {
                                        std::thread::sleep(std::time::Duration::from_millis(1));
                                    }
                                    continue;
                                }
                                return Err(CoreError::Json(
                                    "input queue full; peer too slow".into(),
                                ));
                            }
                            Err(mpsc::error::TrySendError::Closed(())) => break,
                        }
                    }
                }
            }
        }

        // Channel is closed or dropped; check if seat is remote for grace period buffering
        let is_remote =
            self.shared.input_engine.lock().expect("engine").seat() == CursorSeat::Remote;
        if is_remote {
            let in_grace = {
                let mut dl = self
                    .shared
                    .input_reconnect_deadline
                    .lock()
                    .expect("deadline");
                match *dl {
                    Some(d) => std::time::Instant::now() < d,
                    None => {
                        *dl = Some(
                            std::time::Instant::now() + std::time::Duration::from_millis(2500),
                        );
                        true
                    }
                }
            };
            if in_grace {
                let mut buf = self.shared.input_buffered_frames.lock().expect("buffered");
                for ev in events {
                    let frame = ev.to_frame()?;
                    let ev_is_move = frame.ty == tetherly_core::TYPE_INPUT_MOVE_FINE
                        || frame.ty == tetherly_core::TYPE_INPUT_MOVE;
                    if ev_is_move {
                        if let Some(last) = buf.back_mut() {
                            if last.ty == tetherly_core::TYPE_INPUT_MOVE_FINE
                                || last.ty == tetherly_core::TYPE_INPUT_MOVE
                            {
                                *last = frame;
                                continue;
                            }
                        }
                    }
                    if buf.len() >= 64 {
                        if let Some(pos) = buf.iter().position(|f| {
                            f.ty == tetherly_core::TYPE_INPUT_MOVE_FINE
                                || f.ty == tetherly_core::TYPE_INPUT_MOVE
                        }) {
                            buf.remove(pos);
                        } else if ev_is_move {
                            continue;
                        }
                    }
                    buf.push_back(frame);
                }
                return Ok(());
            }
        }
        Err(CoreError::Json("input channel closed".into()))
    }

    pub(super) fn coalesce_outbound_move_counted(
        first: InnerFrame,
        rx: &mut mpsc::Receiver<InnerFrame>,
    ) -> (InnerFrame, Option<InnerFrame>, u64) {
        let is_move = |f: &InnerFrame| {
            f.ty == tetherly_core::TYPE_INPUT_MOVE_FINE || f.ty == tetherly_core::TYPE_INPUT_MOVE
        };
        if !is_move(&first) {
            return (first, None, 0);
        }
        let mut latest = first;
        let mut coalesced: u64 = 0;
        while let Ok(next) = rx.try_recv() {
            if is_move(&next) {
                latest = next;
                coalesced += 1;
            } else {
                return (latest, Some(next), coalesced);
            }
        }
        (latest, None, coalesced)
    }

    #[cfg(test)]
    pub(super) fn coalesce_outbound_move(
        first: InnerFrame,
        rx: &mut mpsc::Receiver<InnerFrame>,
    ) -> (InnerFrame, Option<InnerFrame>) {
        let (latest, next, _) = Self::coalesce_outbound_move_counted(first, rx);
        (latest, next)
    }

    pub(crate) fn attach_input_server(&self, mut sess: ActiveSession) {
        let peer_id = sess.peer_id.clone();
        let (tx, mut rx) = mpsc::channel::<InnerFrame>(SESSION_QUEUE_DEPTH);

        let was_in_grace = self
            .shared
            .input_reconnect_deadline
            .lock()
            .expect("deadline")
            .take()
            .is_some();
        let is_remote =
            self.shared.input_engine.lock().expect("engine").seat() == CursorSeat::Remote;

        if is_remote {
            // Drain buffered frames FIRST so multi-hop `[Enter, Move]` or earlier-seq
            // events never trail behind higher-seq `resume_remote` frames (which
            // caused `InputClient` to drop buffered frames due to `ev.seq <= last_seq`).
            let buffered: Vec<InnerFrame> = {
                let mut buf = self.shared.input_buffered_frames.lock().expect("buffered");
                buf.drain(..).collect()
            };
            let buf_count = buffered.len();
            let has_buffered_enter = buffered
                .iter()
                .any(|f| f.ty == tetherly_core::TYPE_INPUT_ENTER);

            if has_buffered_enter {
                for f in buffered {
                    let _ = tx.try_send(f);
                }
            } else {
                for f in &buffered {
                    if let Ok(ev) = tetherly_core::InputEvent::from_frame(f) {
                        if let tetherly_core::InputKind::Move { x, y } = ev.kind {
                            if y == tetherly_core::SCREEN_UNITS {
                                tracing::info!(
                                    rem_x = x,
                                    rem_y = y,
                                    "buffer flush: edge-clamp move"
                                );
                            }
                        }
                    }
                }
                let resume_frames: Vec<InnerFrame> = {
                    let mut engine = self.shared.input_engine.lock().expect("engine");
                    let mut frames = Vec::with_capacity(buffered.len() + 2);
                    let enter_seq = engine.next_seq();
                    engine.note_seq(enter_seq);
                    if let Ok(f) = InputEvent::enter(enter_seq).to_frame() {
                        frames.push(f);
                    }
                    let mut buffered_had_move = false;
                    for f in buffered {
                        if let Ok(mut ev) = tetherly_core::InputEvent::from_frame(&f) {
                            if matches!(ev.kind, tetherly_core::InputKind::Move { .. }) {
                                buffered_had_move = true;
                            }
                            let seq = engine.next_seq();
                            engine.note_seq(seq);
                            ev.seq = seq;
                            if let Ok(reseq) = ev.to_frame() {
                                frames.push(reseq);
                            }
                        } else {
                            frames.push(f);
                        }
                    }
                    if !buffered_had_move {
                        let sync_seq = engine.next_seq();
                        engine.note_seq(sync_seq);
                        let (rem_x, rem_y) = engine.remote_pos();
                        if let Ok(sync_mv) = InputEvent::move_to(sync_seq, rem_x, rem_y).to_frame()
                        {
                            frames.push(sync_mv);
                        }
                    }
                    if let Some(f) = frames.get(1) {
                        if let Ok(ev) = tetherly_core::InputEvent::from_frame(f) {
                            if let tetherly_core::InputKind::Move { x, y } = ev.kind {
                                tracing::info!(
                                    rem_x = x,
                                    rem_y = y,
                                    was_in_grace,
                                    is_remote,
                                    "resume_remote replayed move"
                                );
                            }
                        }
                    }
                    frames
                };
                for f in resume_frames {
                    let _ = tx.try_send(f);
                }
            }
            tracing::info!(peer = %peer_id, buf_count, has_buffered_enter, "input session resumed; flushed buffered frames");
        } else {
            self.shared
                .input_buffered_frames
                .lock()
                .expect("buffered")
                .clear();
        }

        let channel_gen = INPUT_CHANNEL_SEQ.fetch_add(1, Ordering::SeqCst);
        let peer_ip = sess.peer_addr.ip();
        {
            let mut out = self.shared.input_out.lock().expect("input_out");
            *self
                .shared
                .input_peer_down_evicted_gen
                .lock()
                .expect("input_peer_down_evicted_gen") = None;
            *out = Some((channel_gen, tx));
        }
        *self.shared.input_out_ip.lock().expect("input_out_ip") = Some(peer_ip);
        *self.shared.input_out_peer.lock().expect("input_out_peer") = Some(peer_id.clone());
        *self.shared.input_peer.lock().expect("input_peer") = Some(peer_id.clone());
        self.trace_input(
            "channel_open",
            format!("input channel to {peer_id} gen={channel_gen}"),
        );
        let current_seat = self.input_seat_str();
        self.emit(UiEvent::input_seat_changed(
            current_seat,
            true,
            Some(peer_id.to_string()),
        ));
        let mut stop = self.shared.shutdown.subscribe();
        let node = self.clone_handle();
        // Epoch the grant slot had when THIS pump took over: the teardown
        // below may only release a grant this pump actually served. A newer
        // pre-arm (takeover attach overwrites the slot synchronously) must
        // survive this pump's death — the peer's ACCEPTED resp matches it
        // (CI m3_11 / production 2026-11-11).
        let grant_epoch = self
            .shared
            .active_input_tunnel
            .lock()
            .expect("active_input_tunnel")
            .as_ref()
            .map(|s| s.pre_arm_epoch);
        // Fine-grid Move frames (TYPE_INPUT_MOVE_FINE) only reach peers that
        // advertise `inputunits=<SCREEN_UNITS>`; older builds get the legacy
        // 1000-unit frame. Unknown caps (not received yet) downgrade too —
        // legacy is understood by every build. Re-probed at most once a
        // second until the peer is seen to support it.
        let mut fine_ok = node.peer_supports_fine_input(&peer_id);
        let mut fine_probe_at = std::time::Instant::now();
        tokio::spawn(async move {
            let mut pending_outbound: Option<InnerFrame> = None;
            loop {
                let first_outbound = if let Some(pending) = pending_outbound.take() {
                    if *stop.borrow() {
                        break;
                    }
                    Some(pending)
                } else {
                    tokio::select! {
                        _ = stop.changed() => {
                            if *stop.borrow() {
                                break;
                            }
                            None
                        }
                        outbound = rx.recv() => {
                            match outbound {
                                Some(first) => Some(first),
                                None => {
                                    node.trace_input(
                                        "pump_exit",
                                        format!("controller pump outbound slot dropped peer={peer_id}"),
                                    );
                                    break;
                                }
                            }
                        }
                        inbound = sess.recv_inner() => {
                            match inbound {
                                Ok(frame) => {
                                    let f_len = (frame.payload.len() + 12) as u64;
                                    node.shared.telemetry.record_input_rx(f_len);
                                    if let Ok(ev) = InputEvent::from_frame(&frame) {
                                        if matches!(ev.kind, tetherly_core::InputKind::Leave) {
                                            node.drag_handoff_on_return();
                                            node.shared.input_engine.lock().expect("engine").on_remote_leave();
                                            *node.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
                                            *node.shared.input_wheel_rem.lock().expect("wheel_rem") =
                                                (0.0, 0.0);
                                            node.release_input_tunnel_local("target returned to its local seat");
                                            node.disarm_input_capture();
                                            let (cx, cy) = node.shared.input_engine.lock().expect("engine").local_pos();
                                            let (vx, vy, _, _) = crate::platform::cached_virtual_desktop_bounds();
                                            crate::platform::warp_mouse_position(vx + cx, vy + cy);
                                            node.emit(UiEvent::input_seat_changed(
                                                "local",
                                                true,
                                                Some(sess.peer_id.to_string()),
                                            ));
                                        }
                                    }
                                }
                                Err(e) => {
                                    let err_s = e.to_string();
                                    if err_s.contains("stream closed during header")
                                        || err_s.contains("Connection reset")
                                        || err_s.contains("Broken pipe")
                                    {
                                        tracing::info!("input server: peer session closed cleanly ({err_s})");
                                    } else {
                                        tracing::warn!(%e, "input server: session recv ended; closing");
                                    }
                                    node.trace_input(
                                        "pump_exit",
                                        format!("controller pump recv error peer={peer_id}: {err_s}"),
                                    );
                                    break;
                                }
                            }
                            None
                        }
                    }
                };
                if let Some(first) = first_outbound {
                    let (mut frame, next_pending, coalesced) =
                        Self::coalesce_outbound_move_counted(first, &mut rx);
                    if coalesced > 0 {
                        node.shared
                            .input_tx_moves_coalesced
                            .fetch_add(coalesced, std::sync::atomic::Ordering::Relaxed);
                    }
                    pending_outbound = next_pending;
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
                        tracing::warn!("input server: peer send failed; closing");
                        node.trace_input(
                            "pump_exit",
                            format!("controller pump send failed peer={peer_id}"),
                        );
                        break;
                    }
                    node.shared.telemetry.record_input_tx(f_len);
                }
            }
            let was_current_channel = {
                let mut out = node.shared.input_out.lock().expect("input_out");
                if out.as_ref().is_some_and(|(gen, _)| *gen == channel_gen) {
                    *out = None;
                    *node.shared.input_out_ip.lock().expect("input_out_ip") = None;
                    *node.shared.input_out_peer.lock().expect("input_out_peer") = None;
                    true
                } else {
                    let mut evicted = node
                        .shared
                        .input_peer_down_evicted_gen
                        .lock()
                        .expect("input_peer_down_evicted_gen");
                    if out.is_none() && *evicted == Some(channel_gen) {
                        *evicted = None;
                        true
                    } else {
                        false
                    }
                }
            };

            // Supersession guard: this teardown must only run while this
            // task's session is still the current one (same peer, same
            // Controller role). On a takeover the peer demotes us (role ->
            // Target) and rebuilds the channel — the dying task must NOT
            // touch seat/engine/grace state. This exact race shipped a bug
            // where the demoted side's dying task flipped the freshly
            // rebuilt session back to Local.
            let still_current = {
                let (role_now, epoch_now) = {
                    let guard = node
                        .shared
                        .active_input_tunnel
                        .lock()
                        .expect("active_input_tunnel");
                    let role = guard
                        .as_ref()
                        .map(|s| s.role)
                        // Bare input channels (no tunnel session) keep the legacy
                        // controller-side cleanup; only an actual demotion
                        // (role = Target) suppresses it.
                        .unwrap_or(InputTunnelRole::Controller);
                    (role, guard.as_ref().map(|s| s.pre_arm_epoch))
                };
                let peer_now = node.shared.input_peer.lock().expect("input_peer").clone();
                let epoch_matches = match (grant_epoch, epoch_now) {
                    (Some(g), Some(e)) => g == e,
                    (None, Some(_)) | (Some(_), None) => was_current_channel,
                    (None, None) => true,
                };
                was_current_channel
                    && role_now == InputTunnelRole::Controller
                    && epoch_matches
                    && peer_now.as_ref().map(|d| d.to_string()).as_deref() == Some(peer_id.as_str())
            };
            if !still_current {
                return;
            }

            let is_remote =
                node.shared.input_engine.lock().expect("engine").seat() == CursorSeat::Remote;
            let was_remote = is_remote;
            let is_shutting_down = *node.shared.shutdown.subscribe().borrow();

            if is_remote && !is_shutting_down {
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2500);
                *node
                    .shared
                    .input_reconnect_deadline
                    .lock()
                    .expect("deadline") = Some(deadline);
                tracing::info!(peer = %peer_id, "input session disconnected while in Remote seat; entering 2.5s grace period");

                let retry_node = node.clone_handle();
                let target_peer = peer_id.clone();
                tokio::spawn(async move {
                    let mut backoff_ms = 30u64;
                    while std::time::Instant::now() < deadline {
                        tokio::time::sleep(tokio::time::Duration::from_millis(backoff_ms)).await;
                        if std::time::Instant::now() >= deadline {
                            break;
                        }
                        // Do not gate on input_channel_open(): a slot that
                        // is Some but dead (half-open TCP, dead reader)
                        // would spin here forever reporting "re-established".
                        // open_input probes the queue and rebuilds it when
                        // dead; on a healthy channel it returns Ok at once.
                        if retry_node
                            .shared
                            .input_engine
                            .lock()
                            .expect("engine")
                            .seat()
                            != CursorSeat::Remote
                        {
                            tracing::info!(
                                "fast input reconnect: seat is no longer remote; stopping retry"
                            );
                            return;
                        }
                        let remaining =
                            deadline.saturating_duration_since(std::time::Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        if tokio::time::timeout(
                            remaining,
                            retry_node.open_input_settled(&target_peer),
                        )
                        .await
                        .is_ok_and(|res| res.is_ok())
                            && retry_node.input_channel_open_sync()
                        {
                            tracing::info!(peer = %target_peer, "fast input reconnect succeeded");
                            return;
                        }
                        backoff_ms = (backoff_ms * 2).min(200);
                    }

                    if retry_node
                        .shared
                        .input_reconnect_deadline
                        .lock()
                        .expect("deadline")
                        .take()
                        .is_some()
                    {
                        tracing::warn!(peer = %target_peer, "input grace period expired (2.5s); returning seat to local");
                        retry_node
                            .shared
                            .input_buffered_frames
                            .lock()
                            .expect("buffered")
                            .clear();
                        *retry_node.shared.input_peer.lock().expect("input_peer") = None;
                        // Transient, NOT a session end: a pending takeover's grant must
                        // survive the grace window (its ACCEPT resp re-opens the channel).
                        retry_node.rescue_seat_to_local(false);
                    }
                });
            } else {
                *node
                    .shared
                    .input_reconnect_deadline
                    .lock()
                    .expect("deadline") = None;
                node.shared
                    .input_buffered_frames
                    .lock()
                    .expect("buffered")
                    .clear();
                *node.shared.input_peer.lock().expect("input_peer") = None;
                node.shared
                    .input_engine
                    .lock()
                    .expect("engine")
                    .on_peer_gone();
                *node.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
                *node.shared.input_wheel_rem.lock().expect("wheel_rem") = (0.0, 0.0);
                // §102.7 (m3_12 windows red): pump-side teardown visibility —
                // the release trace below only shows the grant side; ring a
                // pump_exit-style entry first so red runs can tell "pump saw
                // its channel die" apart from "release raced a fresh grant".
                node.trace_input(
                    "pump_exit",
                    format!("target pump session gone peer={peer_id}"),
                );
                node.release_input_tunnel_local("peer session gone");
                node.disarm_input_capture();
                if was_remote {
                    let (cx, cy) = node.shared.input_engine.lock().expect("engine").local_pos();
                    let (vx, vy, _, _) = crate::platform::cached_virtual_desktop_bounds();
                    crate::platform::warp_mouse_position(vx + cx, vy + cy);
                }
                node.emit(UiEvent::input_seat_changed("local", false, None));
            }
        });
    }
}
