// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime `capture` handlers split from `runtime/input.rs`.

use super::*;

impl Node {
    pub fn input_port(&self) -> u16 {
        self.shared.bound_input.load(Ordering::SeqCst)
    }

    pub fn input_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.input_port()))
    }

    pub fn input_seat(&self) -> Option<CursorSeat> {
        *self.shared.input_seat.lock().expect("seat")
    }

    /// "remote" while the logical cursor is on a peer, else "local". Encoding
    /// lives here so the UI never has to mirror the enum.
    pub fn input_seat_str(&self) -> &'static str {
        match self.input_seat() {
            Some(CursorSeat::Remote) => "remote",
            _ => "local",
        }
    }

    pub fn input_sink_snapshot(&self) -> MemorySink {
        self.shared.input_sink.lock().expect("sink").clone()
    }

    /// Open the resume-only input channel. Pairing on 45719 is refused.
    pub async fn open_input(&self, peer: &DeviceId) -> Result<(), tetherly_net::NetError> {
        if self.embedded_remote_session_peer().as_deref() == Some(peer.as_str()) {
            return Err(tetherly_net::NetError::Handshake);
        }
        // Single dialer: concurrent callers (link watcher tick, takeover
        // attach, UI) must not open competing connections to the same peer —
        // the loser's session becomes a zombie and its eventual teardown
        // flips `input_out`/seat events while the winner is serving. The
        // caller that lost the race returns Ok: the in-flight dial will
        // establish the channel, and a later tick re-checks.
        // A channel that still has a sender but no live reader (a takeover
        // demolished the peer side, the dial task died late, TCP went
        // half-open) makes `input_out.is_some()` a lie: every crossing's
        // Enter+Move lands in the mpsc buffer and nothing ever reaches the
        // peer — the "black hole" seen in production. Probe with a harmless
        // ClipHint (the client counts it without touching the cursor) and
        // rebuild on a dead queue instead of trusting the slot.
        if self.input_channel_open_sync() {
            let (live_ip, live_is_relay) = self
                .shared
                .live
                .lock()
                .expect("live")
                .get(peer)
                .map(|p| (p.addr.ip(), p.path == tetherly_core::PathKind::Relay))
                .map_or((None, false), |(ip, r)| (Some(ip), r));
            let connected_ip = *self.shared.input_out_ip.lock().expect("input_out_ip");
            let ip_matches = if live_is_relay {
                true
            } else {
                match (connected_ip, live_ip) {
                    (Some(c), Some(l)) => c == l,
                    _ => true,
                }
            };
            let same_peer = ip_matches
                && self
                    .shared
                    .input_out_peer
                    .lock()
                    .expect("input_out_peer")
                    .as_ref()
                    .is_none_or(|p| p == peer);
            let probe_alive = if same_peer {
                let probe = {
                    let mut engine = self.shared.input_engine.lock().expect("engine");
                    let seq = engine.next_seq();
                    engine.note_seq(seq);
                    InputEvent::clip_hint(seq).to_frame()
                };
                match probe {
                    Ok(frame) => {
                        let tx_opt = self
                            .shared
                            .input_out
                            .lock()
                            .expect("input_out")
                            .as_ref()
                            .map(|(_, tx)| tx.clone());
                        match tx_opt {
                            Some(tx) => !matches!(
                                tx.try_send(frame),
                                Err(mpsc::error::TrySendError::Closed(_))
                            ),
                            None => false,
                        }
                    }
                    Err(_) => false,
                }
            } else {
                false
            };
            if probe_alive {
                return Ok(());
            }
            if same_peer {
                warn!("input channel probe found a dead queue; rebuilding");
            } else {
                info!(%peer, ?connected_ip, ?live_ip, "switching or migrating outbound input channel to target peer");
            }
            *self.shared.input_out.lock().expect("input_out") = None;
            *self.shared.input_out_ip.lock().expect("input_out_ip") = None;
            *self.shared.input_out_peer.lock().expect("input_out_peer") = None;
        }
        if self
            .shared
            .input_dialing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(());
        }
        struct ResetDialing<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for ResetDialing<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _reset_dialing = ResetDialing(&self.shared.input_dialing);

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
        if self.embedded_remote_session_peer().as_deref() == Some(peer.as_str()) {
            return Err(tetherly_net::NetError::Handshake);
        }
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
        if self.embedded_remote_session_peer().as_deref() == Some(peer.as_str()) {
            return Err(tetherly_net::NetError::Handshake);
        }
        self.attach_input_server(sess);
        Ok(())
    }

    /// `open_input` for callers that report channel state (the start API):
    /// when another task's dial holds the single-dialer gate, `open_input`
    /// returns Ok immediately, so wait (bounded) for that dial to finish
    /// before the caller inspects `input_out`.
    pub async fn open_input_settled(&self, peer: &DeviceId) -> Result<(), tetherly_net::NetError> {
        if self.embedded_remote_session_peer().as_deref() == Some(peer.as_str()) {
            return Err(tetherly_net::NetError::Handshake);
        }
        self.open_input(peer).await?;
        // Connect (3 s) + handshake bound the other dial; 5 s covers both
        // without hanging the API on a wedged task.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while self.shared.input_dialing.load(Ordering::SeqCst)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if self.embedded_remote_session_peer().as_deref() == Some(peer.as_str()) {
            return Err(tetherly_net::NetError::Handshake);
        }
        let settled_for_peer = |node: &Node| {
            node.input_channel_open_sync()
                && node
                    .shared
                    .input_out_peer
                    .lock()
                    .expect("input_out_peer")
                    .as_ref()
                    .is_none_or(|p| p == peer)
        };
        if !settled_for_peer(self) {
            self.open_input(peer).await?;
            while self.shared.input_dialing.load(Ordering::SeqCst)
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if self.embedded_remote_session_peer().as_deref() == Some(peer.as_str()) {
                return Err(tetherly_net::NetError::Handshake);
            }
            if !settled_for_peer(self) {
                return Err(tetherly_net::NetError::Handshake);
            }
        }
        Ok(())
    }

    /// True while an input control channel to a peer is attached.
    #[inline]
    pub fn input_channel_open_sync(&self) -> bool {
        self.shared.input_out.lock().expect("input_out").is_some()
    }

    /// True while an input control channel to a peer is attached. The UI uses
    /// this to dial the channel on demand instead of tracking sessions.
    pub async fn input_channel_open(&self) -> bool {
        self.input_channel_open_sync()
    }

    /// Controller: stop forwarding local input to the remote seat and release
    /// the channel. The mouse capture hook stays installed (it is cheap and
    /// needed for edge-crossing detection while local), but the REMOTE-seat
    /// arming must be released immediately: on macOS `arm_input_capture` is
    /// what disassociated the hardware mouse and hid the cursor behind
    /// shields, so leaving it armed after a takeover demotion keeps this
    /// machine in "controlling someone" state (hidden cursor, unassociated
    /// mouse) while it is now the controlled target. The capture worker's
    /// tail only realigns armed-state on the next LOCAL physical event,
    /// which may never come while injected remote moves pass the tap.
    fn cancel_active_drag_handoff(&self) {
        let relayed = {
            let mut st = self.shared.drag_handoff.lock().expect("drag_handoff");
            st.local_lmb_down = false;
            st.relayed.take()
        };
        self.drag_handoff_on_return();
        if let Some(r) = relayed {
            let node = self.clone_handle();
            let rt = tokio::runtime::Handle::try_current()
                .ok()
                .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
            if let Some(h) = rt {
                h.spawn(async move {
                    let msg = tetherly_core::drag::DragControlMsg::RemoteDragRelay {
                        action: tetherly_core::drag::DragRelayAction::Cancel,
                    };
                    let _ = node.send_drag_control(&r.source_peer, &msg).await;
                });
            }
        }
    }

    pub async fn input_stop(&self) -> Result<(), CoreError> {
        self.cancel_active_drag_handoff();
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
        *self.shared.input_out.lock().expect("input_out") = None;
        *self.shared.input_out_ip.lock().expect("input_out_ip") = None;
        *self.shared.input_out_peer.lock().expect("input_out_peer") = None;
        let peer = self.shared.input_peer.lock().expect("input_peer").take();
        self.shared
            .input_engine
            .lock()
            .expect("engine")
            .on_peer_gone();
        *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
        *self.shared.input_wheel_rem.lock().expect("input_wheel_rem") = (0.0, 0.0);
        // An operator-ordered stop ends the tunnel grant too — a stale
        // Target role would keep hijacking local mouse events into the
        // reverse-arming branch after the stop (production 2026-11-11).
        self.release_input_tunnel_local("input stopped");
        self.disarm_input_capture();
        self.emit(UiEvent::input_seat_changed(
            "local",
            false,
            peer.as_ref().map(|p| p.to_string()),
        ));
        Ok(())
    }

    /// Arm low-level input capture: enable keyboard swallowing, disassociate hardware mouse, and hide local cursor.
    pub fn arm_input_capture(&self) {
        if let Ok(guard) = self.shared.input_hook_control.lock() {
            if let Some(ref control) = *guard {
                if self.input_engine_seat() == CursorSeat::Remote {
                    let _ = control.set_keyboard(true);
                }
            }
        }
    }

    /// v0.2.33: Windows hides the system cursors BEFORE the center park
    /// warp and restores them only AFTER the return warp, so the arrow is
    /// never painted at screen center. macOS keeps its proven order (warp,
    /// then dissociate+hide; re-associate, then warp home).
    pub(super) const CURSOR_HIDE_AROUND_WARPS: bool = cfg!(windows);

    /// Seat moved to Remote: park the physical cursor and arm capture.
    /// `hide_first` hides the local cursor before the park warp.
    pub(super) fn enter_remote_seat_capture(&self, park_x: i32, park_y: i32, hide_first: bool) {
        {
            let guard = self.shared.input_hook_control.lock();
            if hide_first {
                self.trace_input("cursor_hide", "before park warp");
                if let Ok(ref g) = guard {
                    if let Some(ref control) = **g {
                        control.hide_cursor();
                    }
                }
            }
            tracing::debug!(park_x, park_y, "park warp before remote roaming");
            self.trace_input("park_warp", format!("({park_x},{park_y})"));
            crate::platform::warp_mouse_position_dismiss_hover(park_x, park_y);
            if !hide_first {
                self.trace_input("cursor_hide", "with capture arm");
            }
            if let Ok(ref g) = guard {
                if let Some(ref control) = **g {
                    if self.input_engine_seat() == CursorSeat::Remote {
                        let _ = control.set_keyboard(true);
                    } else if hide_first {
                        let _ = control.set_keyboard(false);
                    }
                }
            }
        }
        self.schedule_keyboard_blocked_check();
    }

    /// Seat returned to Local: disarm capture and put the cursor back at
    /// the engine's local position `(lx, ly)` translated by virtual-desktop origin.
    /// `restore_last` warps home before the cursor is shown again.
    pub(super) fn leave_remote_seat_capture(&self, lx: i32, ly: i32, restore_last: bool) {
        let (vx, vy, _, _) = crate::platform::cached_virtual_desktop_bounds();
        let (x, y) = (lx + vx, ly + vy);
        if restore_last {
            self.trace_input("return_warp", format!("({x},{y})"));
            crate::platform::warp_mouse_position(x, y);
            self.trace_input("cursor_restore", "after return warp");
            self.disarm_input_capture();
        } else {
            self.trace_input("cursor_restore", "before return warp");
            self.disarm_input_capture();
            self.trace_input("return_warp", format!("({x},{y})"));
            crate::platform::warp_mouse_position(x, y);
        }
    }

    /// Check if low-level keyboard hook is currently armed and actively swallowing keystrokes.
    pub fn is_keyboard_armed(&self) -> bool {
        if let Ok(guard) = self.shared.input_hook_control.lock() {
            if let Some(ref control) = *guard {
                return control.is_armed();
            }
        }
        false
    }

    /// Disarm low-level input capture: disable keyboard swallowing and re-associate mouse cursor.
    /// This is the master safety valve ensuring the local machine's input is never trapped or locked.
    pub fn disarm_input_capture(&self) {
        if let Ok(guard) = self.shared.input_hook_control.lock() {
            if let Some(ref control) = *guard {
                let _ = control.set_keyboard(false);
            }
        }
    }

    /// Start the controller-side capture: low-level mouse hook (edge
    /// detection) and a keyboard hook armed only while the seat is remote.
    /// Events feed the same edge state machine `drive_input` uses, so CI and
    /// production share one path.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn spawn_input_capture(&self) -> Result<(), CoreError> {
        self.sync_hotkeys_to_platform();
        let (tx, rx) = crate::platform::input_hook_channel();
        let control = crate::platform::start_input_hooks(tx)?;
        // Move, never clone: HookControl is Copy on Windows (clippy
        // clone_on_copy) and Clone-only on macOS; `control` is not used again.
        *self.shared.input_hook_control.lock().expect("hook_control") = Some(control);
        let (_, _, vw, vh) = crate::platform::cached_virtual_desktop_bounds();
        {
            let initial_edge = self
                .input_policy()
                .edge
                .as_deref()
                .and_then(|e| e.parse::<tetherly_core::ScreenEdge>().ok())
                .or_else(|| {
                    let layout = self.shared.topology_layout.lock().expect("topology_layout");
                    [
                        DisplayEdge::Left,
                        DisplayEdge::Right,
                        DisplayEdge::Top,
                        DisplayEdge::Bottom,
                    ]
                    .into_iter()
                    .find(|e| layout.neighbors.contains_key(e))
                    .map(Into::into)
                })
                .unwrap_or(tetherly_core::ScreenEdge::Right);
            let mut engine = self.shared.input_engine.lock().expect("engine");
            engine.resize(vw.max(1), vh.max(1));
            engine.set_edge(initial_edge);
        }
        let node = self.clone_handle();
        std::thread::Builder::new()
            .name("tetherly-input-capture".into())
            .spawn(move || {
            // §218: the capture worker drains the hook queue and ships the
            // roaming frames; under high CPU it competes with the screen
            // pump's inline encode work on the same machine. Lift it above
            // that load (macOS QoS; elsewhere inherits the process lift).
            if !crate::platform::set_current_thread_user_interactive() {
                tracing::debug!(
                    "input capture worker: QoS lift declined; running at inherited class"
                );
            }
            #[cfg(target_os = "macos")]
            let mut local_buttons_down: u8 = 0;
            while let Some(ev) = rx.recv() {
                // A failed send means the remote input channel is not open (yet)
                // or just closed. That is transient, not fatal: keep the hook
                // alive so a later `open_input` starts delivering again, rather
                // than wedging input sharing until process restart. Events are
                // paced by real user input, so retrying cannot busy-spin.
                let mut cur_ev = ev;
                loop {
                    match cur_ev {
                        crate::platform::RawInput::Move {
                            mut x,
                            mut y,
                            mut dx,
                            mut dy,
                        } => {
                            // Coalesce backlogged consecutive Move frames to eliminate queue delay
                            let mut next_non_move = None;
                            let mut cap_coalesced: u64 = 0;
                            while let Some(next) = rx.try_recv() {
                                match next {
                                    crate::platform::RawInput::Move {
                                        x: nx,
                                        y: ny,
                                        dx: ndx,
                                        dy: ndy,
                                    } => {
                                        x = nx;
                                        y = ny;
                                        dx += ndx;
                                        dy += ndy;
                                        cap_coalesced += 1;
                                    }
                                    other => {
                                        next_non_move = Some(other);
                                        break;
                                    }
                                }
                            }
                            if cap_coalesced > 0 {
                                node.shared
                                    .input_capture_coalesced
                                    .fetch_add(cap_coalesced, std::sync::atomic::Ordering::Relaxed);
                            }
                            let (vx, vy, vw, vh) = crate::platform::cached_virtual_desktop_bounds();
                            let (pw, ph) = crate::platform::cached_screen_size();
                            let (w, h) = (vw.max(1), vh.max(1));
                            let (pw, ph) = (pw.max(1), ph.max(1));
                            let (local_x, local_y) = (x.saturating_sub(vx), y.saturating_sub(vy));
                            let (res_ok, seat_after_delta) =
                                match node.drive_input_delta_with_seat(local_x, local_y, dx, dy, w, h) {
                                    Ok((_edge, seat)) => (true, seat),
                                    Err(e) => {
                                        if node.input_engine_seat() == CursorSeat::Remote {
                                            tracing::warn!(%e, "network error while in remote seat; emergency rescue to local");
                                            let (events, (cx, cy)) = {
                                                let mut server =
                                                    node.shared.input_engine.lock().expect("engine");
                                                server.force_local();
                                                (server.drain(), server.local_pos())
                                            };
                                            let _ = node.send_input_events(events, "hook_rescue");
                                            *node.shared.input_seat.lock().expect("seat") =
                                                Some(CursorSeat::Local);
                                            *node
                                                .shared
                                                .input_wheel_rem
                                                .lock()
                                                .expect("input_wheel_rem") = (0.0, 0.0);
                                            node.leave_remote_seat_capture(
                                                cx,
                                                cy,
                                                Node::CURSOR_HIDE_AROUND_WARPS,
                                            );
                                            node.release_input_tunnel_local(
                                                "emergency rescue to local",
                                            );
                                            node.emit(UiEvent::input_seat_changed(
                                                "local", false, None,
                                            ));
                                        }
                                        (false, CursorSeat::Local)
                                    }
                                };
                            let _ = res_ok;
                            // Deskflow MSWindowsComputer::onMouseMove
                            // alignment: while roaming Remote on the Windows
                            // hook-diff pipeline, pull the physical cursor
                            // back to screen center after every consumed
                            // motion batch, so the delta chain — anchored at
                            // the warp target by the echo gate — always
                            // measures genuine hand motion from center and
                            // can never saturate at a screen boundary (the
                            // controller hand and the remote cursor own
                            // independent positions). The entry batch is
                            // covered by the park warp in
                            // `drive_input_delta`; the decision method is
                            // seat-scoped (Remote-only) and the skip below
                            // only short-circuits a redundant same-position
                            // warp on the entry batch itself.
                            //
                            // §231: macOS too. Its dissociation was never
                            // honored in production, so the hidden cursor
                            // tracked the hand during Remote and surfaced
                            // as a second pointer after a Space switch. The
                            // tap now measures position deltas like the
                            // Windows hook. Only batches that carried motion
                            // recenter: a zero batch would turn every warp
                            // echo into another warp.
                            // On macOS, recenter only when the unassociated pointer
                            // drifts outside the center deadband (w/4, h/4) so 1000Hz+
                            // mice do not suffer warp-echo races. On Windows, WH_MOUSE_LL
                            // returning 1 already pins the physical cursor at park center.
                            #[cfg(not(target_os = "macos"))]
                            let _ = (pw, ph, seat_after_delta);
                            #[cfg(target_os = "macos")]
                            if (dx, dy) != (0, 0) && seat_after_delta == CursorSeat::Remote
                            {
                                if let Some((rx, ry)) = node.roaming_recenter_target(pw, ph) {
                                    let (cur_x, cur_y) = (x, y);
                                    if crate::platform::mac_roaming_recenter_needed(
                                        cur_x, cur_y, rx, ry, pw, ph,
                                    ) && !crate::platform::warp_marker_fresh()
                                    {
                                        crate::platform::warp_mouse_position(rx, ry);
                                    }
                                }
                                if local_buttons_down == 0 {
                                    if let Some(n) = crate::platform::maybe_rehide_captured_cursor()
                                    {
                                        node.trace_input("cursor_rehide", format!("count={n}"));
                                    }
                                }
                            }
                            #[cfg(target_os = "macos")]
                            if seat_after_delta != CursorSeat::Remote {
                                local_buttons_down = 0;
                            }
                            if let Some(other) = next_non_move {
                                cur_ev = other;
                                continue;
                            }
                            break;
                        }
                        crate::platform::RawInput::Button { mask, down } => {
                            #[cfg(target_os = "macos")]
                            {
                                if down {
                                    local_buttons_down |= mask;
                                } else {
                                    local_buttons_down &= !mask;
                                }
                            }
                            let _ = node.drive_input_button(mask, down);
                            break;
                        }
                        crate::platform::RawInput::Wheel { mut dx, mut dy } => {
                            let mut next_non_wheel = None;
                            let mut wheel_coalesced: u64 = 0;
                            while let Some(next) = rx.try_recv() {
                                match next {
                                    crate::platform::RawInput::Wheel { dx: ndx, dy: ndy } => {
                                        dx = dx.saturating_add(ndx);
                                        dy = dy.saturating_add(ndy);
                                        wheel_coalesced += 1;
                                    }
                                    other => {
                                        next_non_wheel = Some(other);
                                        break;
                                    }
                                }
                            }
                            if wheel_coalesced > 0 {
                                node.shared
                                    .input_capture_coalesced
                                    .fetch_add(wheel_coalesced, std::sync::atomic::Ordering::Relaxed);
                            }
                            if dx != 0 || dy != 0 {
                                let _ = node.drive_input_wheel(dx, dy);
                            }
                            if let Some(other) = next_non_wheel {
                                cur_ev = other;
                                continue;
                            }
                            break;
                        }
                        crate::platform::RawInput::Key { code, down } => {
                            let _ = node.drive_input_key(code, down);
                            break;
                        }
                        crate::platform::RawInput::GestureSwipe { direction } => {
                            let _ = node.drive_gesture_swipe(direction);
                            break;
                        }
                        crate::platform::RawInput::EmergencyEscape => {
                            #[cfg(target_os = "macos")]
                            {
                                local_buttons_down = 0;
                            }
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
                            let (events, (cx, cy)) = {
                                let mut server = node.shared.input_engine.lock().expect("engine");
                                server.force_local();
                                (server.drain(), server.local_pos())
                            };
                            let _ = node.send_input_events(events, "guard_force_local");
                            *node.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
                            *node
                                .shared
                                .input_wheel_rem
                                .lock()
                                .expect("input_wheel_rem") = (0.0, 0.0);
                            node.leave_remote_seat_capture(
                                cx,
                                cy,
                                Node::CURSOR_HIDE_AROUND_WARPS,
                            );
                            node.release_input_tunnel_local("emergency rescue to local");
                            node.emit(UiEvent::input_seat_changed(
                                "local",
                                node.input_channel_open_sync(),
                                None,
                            ));
                            if node.notify_config().banners_enabled {
                                crate::platform::show_system_toast(
                                    "Tetherly",
                                    "已安全返回本地控制 (三击 Esc / Ctrl+Alt+Esc)",
                                );
                            }
                            break;
                        }
                        crate::platform::RawInput::Hotkey { action_id } => {
                            node.handle_raw_hotkey(action_id);
                            break;
                        }
                    }
                }
                // The keyboard hook records real keystrokes: arm it only for
                // the remote seat, disarm the moment the cursor comes home.
                // Check canonical atomic HookControl state to prevent shadow-variable desync.
                let remote = node.input_engine_seat() == CursorSeat::Remote;
                let is_armed = node.is_keyboard_armed();
                if remote != is_armed {
                    if remote {
                        node.arm_input_capture();
                    } else {
                        node.disarm_input_capture();
                    }
                }
            }
        })
        .map_err(|e| CoreError::Json(format!("spawn input capture worker: {e}")))?;
        self.shared
            .input_capture_active
            .store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Watcher reconciliation for a stranded remote seat (1s tick, no user
    /// input required).
    ///
    /// Production 2026-11-11: after a control stint ended, the peer pushed
    /// its OWN edge crossing (reverse roaming) — but the persistent channel
    /// belonged to the old controller's loop, so this node had no
    /// `input_out`: the push frames buffered into the 2.5s grace window and
    /// then the user's hand stopped. No further local events means the
    /// drive-path guard never runs again: the engine sat Remote with
    /// MOUSE_RELAY armed, swallowing the physical mouse indefinitely
    /// ("Windows 鼠标都动不了了"). Force the seat back to local and let the
    /// watcher's reconnect dial rebuild the channel; the arming alignment
    /// loop revives the mouse on the next tick.
    ///
    /// A genuinely controlled target is never rescued: its engine
    /// legitimately rides Remote while the peer drives it (role receiving /
    /// active session). A pending takeover is protected by the grace
    /// deadline check — its ACCEPT resp re-places the seat.
    /// Pull a stranded Remote seat back to Local: engine force_local + seat
    /// write + capture disarm + cursor warp + UI event. Shared by every
    /// rescue path (channel-closed guard, ghost-roam guard, send-failure,
    /// watcher reconcile) so a change to the rescue semantics can never be
    /// applied to one path and missed by another (m6_10 lesson).
    ///
    /// `release_grant` is ONLY for the watcher reconcile: it already proved
    /// the grant is unrescuable (no channel, no grace, no receiving role).
    /// The drive-path rescues must keep a pending takeover's pre-armed grant
    /// alive — the peer's late ACCEPT still matches it (CI m3_11); releasing
    /// there dead-ends the takeover.
    pub(crate) fn rescue_seat_to_local(&self, release_grant: bool) -> (i32, i32) {
        self.cancel_active_drag_handoff();
        // The engine guard must be dropped before the release: it relocks
        // the engine (`set_remote_screen(None)`) and a std Mutex relock on
        // the same thread deadlocks the watcher (v0.2.48).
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
        let (leave_events, (cx, cy)) = {
            let mut engine = self.shared.input_engine.lock().expect("engine");
            engine.force_local();
            (engine.drain(), engine.local_pos())
        };
        if self.input_channel_open_sync() && !leave_events.is_empty() {
            let _ = self.send_input_events(leave_events, "rescue_force_local");
        }
        *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
        *self.shared.input_wheel_rem.lock().expect("input_wheel_rem") = (0.0, 0.0);
        // Warp home before the release restores the cursor (v0.2.48).
        self.leave_remote_seat_capture(cx, cy, Self::CURSOR_HIDE_AROUND_WARPS);
        if release_grant {
            self.release_input_tunnel_local("stranded remote seat rescued");
        }
        self.emit(UiEvent::input_seat_changed(
            "local",
            self.input_channel_open_sync(),
            None,
        ));
        self.trace_input(
            "rescue",
            format!("seat forced local release_grant={release_grant} park=({cx},{cy})"),
        );
        (cx, cy)
    }

    /// Watcher-side attach claim (pub wrapper; same slot as the drive kick).
    pub fn watcher_attach_claim(&self, _peer: &DeviceId) -> bool {
        self.claim_attach()
    }

    /// Release the watcher-side attach claim after its awaited attach.
    pub fn watcher_attach_clear(&self) {
        self.shared
            .input_attaching
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn reconcile_stranded_remote_seat(&self) -> bool {
        if self.input_engine_seat() != CursorSeat::Remote {
            return false;
        }
        // A live Controller grant means roaming is authorized and the
        // remote seat is legitimate. The persistent channel survives
        // session releases, so "channel open" alone is NOT that: the
        // ghost-roam freeze (production 2026-11-11 23:47, both engines
        // Remote, frames flowing, no session anywhere, both physical mice
        // dead until an operator stop) passed exactly this check. Skip
        // only when the grant exists; rescue open-channel-without-grant.
        if self.input_channel_open_sync()
            && self.active_tunnel_role() == Some(tetherly_core::InputTunnelRole::Controller)
        {
            return false;
        }
        let in_grace = {
            let dl = self
                .shared
                .input_reconnect_deadline
                .lock()
                .expect("deadline");
            dl.map(|d| std::time::Instant::now() < d).unwrap_or(false)
        };
        if in_grace {
            return false;
        }
        if self.remote_session_locks_local_roaming()
            || self.active_tunnel_role().is_some_and(|r| r.is_receiving())
        {
            return false;
        }
        let _ = self.rescue_seat_to_local(true);
        tracing::info!(
            "watcher: stranded remote seat rescued (remote seat with no outbound channel and no grace)"
        );
        self.trace_input("reconcile", "watcher rescued stranded remote seat");
        true
    }

    /// Check if low-level input capture hooks are currently active.
    pub fn is_input_capture_active(&self) -> bool {
        self.shared.input_capture_active.load(Ordering::SeqCst)
    }

    /// Dynamically check and arm low-level input capture hooks if not yet active.
    /// Idempotent: returns Ok(true) if already running, or attempts to spawn it.
    ///
    /// §175: the `input_capture_active` flag flips only after
    /// `start_input_hooks` returns (the tap thread blocks on tap
    /// readiness), so the flag alone cannot serialize concurrent callers.
    /// The spawn is admitted by an atomic single-flight claim
    /// (`try_claim_capture_spawn`): exactly one caller spawns; the others
    /// skip and rely on a later tick to re-check.
    pub fn ensure_input_capture(&self) -> Result<bool, CoreError> {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if self.shared.input_capture_active.load(Ordering::SeqCst) {
                return Ok(true);
            }
            if !self.try_claim_capture_spawn() {
                // Another caller's spawn is in flight; it will publish the
                // flag on success. Treat as armed-pending.
                return Ok(true);
            }
            let result = self.spawn_input_capture();
            self.release_capture_spawn_claim();
            match result {
                Ok(()) => {
                    tracing::info!("ensure_input_capture: input capture hooks successfully armed");
                    Ok(true)
                }
                Err(e) => {
                    tracing::debug!(%e, "ensure_input_capture: capture not ready");
                    Err(e)
                }
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Ok(false)
        }
    }

    /// §175 single-flight admission for the hook spawn. `true` = this
    /// caller owns the spawn; `false` = another spawn is in flight.
    // Linux builds never call these (no hooks); the claim test still runs.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    pub(super) fn try_claim_capture_spawn(&self) -> bool {
        self.shared
            .input_capture_spawning
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
    }

    /// Release the spawn claim after the spawn completed (success or
    /// failure), so a later retry can claim it.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    pub(super) fn release_capture_spawn_claim(&self) {
        self.shared
            .input_capture_spawning
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Non-Windows and non-macOS builds have no low-level input hooks: report an honest
    /// error rather than silently doing nothing (Linux hooks are Manual-required per the SSOT).
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn spawn_input_capture(&self) -> Result<(), CoreError> {
        Err(CoreError::Json(
            "input capture is supported on Windows and macOS; Linux hooks are Manual-required"
                .into(),
        ))
    }

    /// Stop input sharing with strongly typed report return.
    pub async fn input_stop_reported(&self) -> Result<InputControlReport, CoreError> {
        let peer = self
            .shared
            .input_peer
            .lock()
            .expect("input_peer")
            .as_ref()
            .map(|p| p.to_string());
        self.input_stop().await?;
        let now = self.shared.clock.unix_ms();
        Ok(InputControlReport {
            ok: true,
            action: "stop".to_string(),
            seat: self.input_seat_str().to_string(),
            channel_open: false,
            peer,
            timestamp_ms: now,
        })
    }
}
