// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime `crossing` handlers split from `runtime/input.rs`.

use super::*;

impl Node {
    /// Edge return of a controller stint: put the cursor home and, when
    /// this node started the stint, drop the tunnel grant.
    ///
    /// v0.2.48: the cursor goes home FIRST. The release disarms capture,
    /// which on Windows restores the system cursors (SPI_SETCURSORS,
    /// 8-14 ms) — run before the return warp, that painted the arrow at
    /// the center park point (the Windows return hitch). After
    /// `leave_remote_seat_capture` the release's disarm is a no-op restore,
    /// and its UI/audit work no longer delays the warp.
    pub(super) fn end_remote_roaming_stint(
        &self,
        x: i32,
        y: i32,
        release_grant: bool,
        restore_last: bool,
    ) {
        self.leave_remote_seat_capture(x, y, restore_last);
        if release_grant {
            self.release_input_tunnel_local("roaming returned to local seat");
        }
    }

    /// Resolve the live peer and configured display edge for background
    /// watcher pre-arming and self-heal reconnects: active tunnel session ->
    /// legacy `input_policy.edge` -> `topology_layout.neighbors` (live peer)
    /// -> single live peer fallback.
    pub fn configured_roaming_target(&self) -> Option<(DeviceId, Option<DisplayEdge>)> {
        let embedded_rd_peer = self.embedded_remote_session_peer();
        if let Some(s) = self
            .shared
            .active_input_tunnel
            .lock()
            .expect("active_input_tunnel")
            .as_ref()
        {
            if embedded_rd_peer.as_deref() != Some(s.peer_id.as_str()) {
                if let Ok(id) = DeviceId::parse(&s.peer_id) {
                    return Some((id, s.requested_edge));
                }
            }
        }
        let live = self.shared.live.lock().expect("live");
        let policy_edge = self
            .policy_edge_str()
            .as_deref()
            .and_then(|e| e.parse::<tetherly_core::DisplayEdge>().ok());
        {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            if let Some(edge) = policy_edge {
                if let Some(n) = layout.neighbors.get(&edge) {
                    if embedded_rd_peer.as_deref() != Some(n.peer_id.as_str()) {
                        if let Ok(id) = DeviceId::parse(&n.peer_id) {
                            if live.contains_key(&id) {
                                return Some((id, Some(edge)));
                            }
                        }
                    }
                }
            }
            if let Some((pref_edge, pref_id)) = self
                .shared
                .preferred_roam_target
                .lock()
                .expect("preferred_roam_target")
                .clone()
            {
                if embedded_rd_peer.as_deref() != Some(pref_id.as_str())
                    && layout
                        .neighbors
                        .get(&pref_edge)
                        .is_some_and(|n| n.peer_id == pref_id.as_str())
                    && live.contains_key(&pref_id)
                {
                    return Some((pref_id, Some(pref_edge)));
                }
            }
            for edge in [
                DisplayEdge::Left,
                DisplayEdge::Right,
                DisplayEdge::Top,
                DisplayEdge::Bottom,
            ] {
                if let Some(n) = layout.neighbors.get(&edge) {
                    if embedded_rd_peer.as_deref() != Some(n.peer_id.as_str()) {
                        if let Ok(id) = DeviceId::parse(&n.peer_id) {
                            if live.contains_key(&id) {
                                return Some((id, Some(edge)));
                            }
                        }
                    }
                }
            }
        }
        let mut peers: Vec<String> = live
            .keys()
            .map(|d| d.to_string())
            .filter(|id| embedded_rd_peer.as_deref() != Some(id.as_str()))
            .collect();
        peers.sort();
        if peers.len() == 1 {
            DeviceId::parse(&peers.pop().expect("single peer"))
                .ok()
                .map(|id| (id, policy_edge))
        } else {
            None
        }
    }

    /// Push local cursor position toward the edge state machine. Crossing the
    /// right edge emits Enter + Move. Seq is monotonic for the life of the
    /// node. No JSON, and never onto 45717. OS hooks stay Manual-required.
    pub fn drive_input(
        &self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<Option<tetherly_core::ScreenEdge>, CoreError> {
        self.drive_input_delta(x, y, 0, 0, width, height)
    }

    /// Inspect `peer_topologies[target_peer]` and `live` to compute which
    /// edges of `target_peer` return to this node (`return_mask`), which edges
    /// hop to another live trusted peer (`hop_mask`), which local edge each
    /// return edge maps back onto (`local_return_edges`), and `target_peer`'s
    /// display size.
    pub(super) fn remote_topology_masks(&self, target_peer: &DeviceId) -> RemoteTopologyMasks {
        let my_id = self.shared.identity.device_id().as_str();
        let (policy_enabled, _, _) = self.input_policy_flags();
        let mut return_mask = 0u8;
        let mut hop_mask = 0u8;
        let mut local_return_edges = [None; 4];
        let mut hop_candidates: [Option<(ScreenEdge, String)>; 4] = [None, None, None, None];
        let mut hop_len = 0usize;
        let screen_from_topo = {
            let topos = self.shared.peer_topologies.lock().expect("peer_topologies");
            if let Some(pt) = topos.get(target_peer.as_str()) {
                for (edge, n) in &pt.neighbors {
                    let se: ScreenEdge = (*edge).into();
                    if n.peer_id == my_id {
                        return_mask |= se.bit();
                        local_return_edges[se.index()] = Some(n.peer_edge.into());
                    } else if policy_enabled && hop_len < 4 {
                        hop_candidates[hop_len] = Some((se, n.peer_id.clone()));
                        hop_len += 1;
                    }
                }
                Some((
                    pt.display.width.max(1) as i32,
                    pt.display.height.max(1) as i32,
                ))
            } else {
                None
            }
        };
        if hop_len > 0 {
            let embedded_rd_peer = self.embedded_remote_session_peer();
            let mut live_ids: [Option<(ScreenEdge, DeviceId)>; 4] = [None, None, None, None];
            let mut live_len = 0usize;
            {
                let live = self.shared.live.lock().expect("live");
                for slot in &mut hop_candidates[..hop_len] {
                    if let Some((se, nid_str)) = slot.take() {
                        if !self.is_blocked(&nid_str)
                            && embedded_rd_peer.as_deref() != Some(nid_str.as_str())
                        {
                            if let Ok(nid) = DeviceId::parse(&nid_str) {
                                if live.contains_key(&nid) {
                                    live_ids[live_len] = Some((se, nid));
                                    live_len += 1;
                                }
                            }
                        }
                    }
                }
            }
            for slot in &mut live_ids[..live_len] {
                if let Some((se, nid)) = slot.take() {
                    if self.input_policy_allows_outbound_peer(&nid) {
                        hop_mask |= se.bit();
                    }
                }
            }
        }
        self.remote_topology_masks_finish(
            target_peer,
            return_mask,
            hop_mask,
            local_return_edges,
            screen_from_topo,
        )
    }

    fn remote_topology_masks_finish(
        &self,
        target_peer: &DeviceId,
        mut return_mask: u8,
        hop_mask: u8,
        mut local_return_edges: [Option<ScreenEdge>; 4],
        screen_from_topo: Option<(i32, i32)>,
    ) -> RemoteTopologyMasks {
        // Fallback if peer's reciprocal neighbor frame hasn't synced yet: check our own layout.
        if return_mask == 0 {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            for (my_edge, n) in &layout.neighbors {
                if n.peer_id == target_peer.as_str() {
                    let se: ScreenEdge = n.peer_edge.into();
                    return_mask |= se.bit();
                    local_return_edges[se.index()] = Some((*my_edge).into());
                }
            }
        }
        let screen = screen_from_topo.or_else(|| {
            self.shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel")
                .as_ref()
                .filter(|s| s.peer_id == target_peer.as_str())
                .and_then(|s| s.capture_width.zip(s.capture_height))
                .map(|(w, h)| (w.max(1) as i32, h.max(1) as i32))
        });
        (return_mask, hop_mask, local_return_edges, screen)
    }

    pub(super) fn px_to_screen_units(px: i32, dim: u32) -> i32 {
        let max_px = (dim.max(1) as i64 - 1).max(1);
        ((px.clamp(0, max_px as i32) as i64 * tetherly_core::SCREEN_UNITS as i64 + max_px / 2)
            / max_px) as i32
    }

    pub(super) fn screen_units_to_px(units: i32, dim: u32) -> i32 {
        let max_px = dim.max(1) as i64 - 1;
        ((units.clamp(0, tetherly_core::SCREEN_UNITS) as i64 * max_px
            + tetherly_core::SCREEN_UNITS as i64 / 2)
            / tetherly_core::SCREEN_UNITS as i64) as i32
    }

    /// Execute a multi-hop cursor transition directly from `old_peer` across
    /// `exit_edge` to the next live peer in `peer_topologies` while staying in
    /// `CursorSeat::Remote`.
    pub(super) fn handle_remote_hop(
        &self,
        old_peer_opt: Option<DeviceId>,
        exit_edge: ScreenEdge,
        exit_rem_x: i32,
        exit_rem_y: i32,
        leave_events: Vec<InputEvent>,
        lmb_down: bool,
    ) -> Result<(), CoreError> {
        let Some(old_peer) = old_peer_opt else {
            return Ok(());
        };
        let (old_topo, next_peer, neighbor, next_display) = {
            let map = self.shared.peer_topologies.lock().expect("peer_topologies");
            let Some(old_topo) = map.get(old_peer.as_str()).cloned() else {
                self.rescue_seat_to_local(true);
                return Ok(());
            };
            let exit_display_edge: DisplayEdge = exit_edge.into();
            let Some(neighbor) = old_topo.neighbors.get(&exit_display_edge).cloned() else {
                self.rescue_seat_to_local(true);
                return Ok(());
            };
            let Ok(next_peer) = DeviceId::parse(&neighbor.peer_id) else {
                self.rescue_seat_to_local(true);
                return Ok(());
            };
            let next_display = map
                .get(next_peer.as_str())
                .map(|p| p.display)
                .unwrap_or_default();
            (old_topo, next_peer, neighbor, next_display)
        };

        let exit_px = Self::screen_units_to_px(exit_rem_x, old_topo.display.width);
        let exit_py = Self::screen_units_to_px(exit_rem_y, old_topo.display.height);
        let (entry_px, entry_py) = map_edge_exit_to_entry(
            &old_topo.display,
            exit_edge.into(),
            (exit_px, exit_py),
            &next_display,
            neighbor.peer_edge,
            neighbor.offset,
        );
        let entry_rem_x = Self::px_to_screen_units(entry_px, next_display.width);
        let entry_rem_y = Self::px_to_screen_units(entry_py, next_display.height);
        let (next_ret_mask, next_hop_mask, next_local_ret, next_screen) =
            self.remote_topology_masks(&next_peer);

        // Coordinate drag carry / relay BEFORE sending Leave to old_peer so the
        // target's detached drag probe knows whether it is carrying to next_peer.
        self.drag_handoff_on_hop(&old_peer, &next_peer, lmb_down);

        // Flush Leave on old_peer's active outbound channel without invoking
        // drag_handoff_on_return().
        let _ = self.send_input_events_raw(leave_events, "drive_hop_leave", false);

        let enter_events = {
            let mut server = self.shared.input_engine.lock().expect("engine");
            server.enter_remote_hop(
                neighbor.peer_edge.into(),
                entry_rem_x,
                entry_rem_y,
                next_screen.or(Some((
                    next_display.width as i32,
                    next_display.height as i32,
                ))),
                next_ret_mask,
                next_hop_mask,
                next_local_ret,
            );
            server.drain()
        };

        let now_ms = self.shared.clock.unix_ms();
        let next_peer_str = next_peer.to_string();
        let session_id = format!("tun_{now_ms}");
        let requested_edge = Some(neighbor.peer_edge.opposite());
        let old_session_id = {
            let mut guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            let old_sid = guard
                .as_ref()
                .filter(|s| s.peer_id == old_peer.as_str())
                .map(|s| s.session_id.clone());
            *guard = Some(ActiveInputTunnelSession {
                session_id: session_id.clone(),
                peer_id: next_peer_str.clone(),
                role: InputTunnelRole::Controller,
                requested_edge,
                entry_x: Some(entry_px),
                entry_y: Some(entry_py),
                capture_width: Some(next_display.width),
                capture_height: Some(next_display.height),
                started_at_ms: now_ms,
                last_activity_ms: now_ms,
                pre_arm_epoch: next_pre_arm_epoch(),
            });
            old_sid
        };
        *self.shared.input_out.lock().expect("input_out") = None;
        *self.shared.input_out_ip.lock().expect("input_out_ip") = None;
        *self.shared.input_out_peer.lock().expect("input_out_peer") = None;
        *self.shared.input_peer.lock().expect("input_peer") = Some(next_peer.clone());
        *self.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Remote);
        self.shared
            .roaming_own_crossing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        *self
            .shared
            .input_reconnect_deadline
            .lock()
            .expect("deadline") = Some(std::time::Instant::now() + Duration::from_millis(2500));
        {
            let mut buf = self.shared.input_buffered_frames.lock().expect("buffered");
            buf.clear();
            for ev in enter_events {
                if let Ok(f) = ev.to_frame() {
                    buf.push_back(f);
                }
            }
        }
        self.trace_input(
            "hop",
            format!(
                "{old_peer} -> {next_peer} exit={exit_edge:?} entry=({entry_px},{entry_py}) rem=({entry_rem_x},{entry_rem_y})"
            ),
        );
        self.emit(UiEvent::input_seat_changed(
            "remote",
            true,
            Some(next_peer_str.clone()),
        ));

        let rt = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
        if let Some(handle) = rt {
            let node = self.clone_handle();
            let my_id = self.shared.identity.device_id().to_string();
            let exit_display_edge: DisplayEdge = exit_edge.into();
            handle.spawn(async move {
                let rel_frame = InputTunnelReleaseFrame {
                    session_id: old_session_id
                        .unwrap_or_else(|| super::tunnel::next_tunnel_session_id(now_ms)),
                    exit_edge: Some(exit_display_edge),
                    return_x: None,
                    return_y: None,
                    reason: "roaming hopped to next screen".to_string(),
                    timestamp_ms: now_ms,
                };
                if let Ok(inner) = rel_frame.to_frame() {
                    let _ = node.send_to(&old_peer, inner).await;
                }
                let req_frame = InputTunnelRequestFrame {
                    session_id,
                    client_device_id: my_id,
                    requested_edge,
                    entry_x: Some(entry_px),
                    entry_y: Some(entry_py),
                    timestamp_ms: now_ms,
                };
                if let Ok(inner) = req_frame.to_frame() {
                    if let Err(e) = node.send_to(&next_peer, inner).await {
                        warn!(peer = %next_peer, %e, "multi-hop tunnel request failed");
                    }
                }
                if let Err(e) = node.open_input(&next_peer).await {
                    for _ in 0..3u8 {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        if node.open_input(&next_peer).await.is_ok() {
                            return;
                        }
                    }
                    warn!(peer = %next_peer, %e, "multi-hop input channel open failed");
                }
            });
        }
        Ok(())
    }

    /// Push local cursor position and displacement delta toward the edge state machine.
    /// When the seat is remote, deltas drive smooth free roaming on the target screen.
    pub fn drive_input_delta(
        &self,
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        width: i32,
        height: i32,
    ) -> Result<Option<tetherly_core::ScreenEdge>, CoreError> {
        self.drive_input_delta_with_seat(x, y, dx, dy, width, height)
            .map(|(edge, _)| edge)
    }

    pub fn drive_input_delta_with_seat(
        &self,
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        width: i32,
        height: i32,
    ) -> Result<(Option<tetherly_core::ScreenEdge>, CursorSeat), CoreError> {
        // Deskflow alignment: while this node is the *target* of an active
        // input tunnel, its engine must not roam. The cursor on this screen
        // is driven by the remote controller, and a locally-observed position
        // touching an edge must never silently promote this node to
        // controller — that race produced two controllers driving each
        // other's cursors (cursor fights / drift).
        //
        // The single exception is the Deskflow "switch at the shared edge":
        // a sustained, deliberate physical push through THIS node's own
        // configured edge requests a polite takeover, making the reverse
        // direction click-free. Everything else stays suppressed.
        //
        // ADR-138: while a remote desktop SESSION is driving this node
        // (SessionTarget), even the deliberate edge-push takeover is
        // suppressed — the session window is the only control surface until
        // it closes (m6_3 asserts the watcher skip too). The CONTROLLER side
        // must NOT be suppressed: its physical deltas are the session's
        // input stream (seat==Remote forwards them over 45719). An
        // unconditional `remote_session_active()` check here dead-ended the
        // controller's MOUSE while its keyboard (drive_input_key, which
        // never had this guard) kept working — the "Windows mouse cannot
        // control the Mac" session bug.
        let (session_drives_this_node, session_drives_this_node_ctrl, embedded_rd_peer) = {
            let guard = self.shared.remote_session.lock().expect("remote_session");
            match guard.as_ref() {
                Some(s) => (
                    s.role.is_receiving(),
                    !s.embedded && !s.role.is_receiving(),
                    if s.embedded {
                        Some(s.peer_id.clone())
                    } else {
                        None
                    },
                ),
                None => (false, false, None),
            }
        };
        let (tunnel_role, tunnel_peer) = {
            let guard = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            match guard.as_ref() {
                Some(s) => (Some(s.role), Some(s.peer_id.clone())),
                None => (None, None),
            }
        };
        if session_drives_this_node || tunnel_role == Some(tetherly_core::InputTunnelRole::Target) {
            if session_drives_this_node {
                return Ok((None, self.input_engine_seat()));
            }
            // Distance arming: a mouse that just got plugged into this
            // machine (or is being bumped on the desk) must traverse a real
            // range before its edge-push may take over. Accumulate
            // coordinate deltas since the last idle gap; a stale gap resets
            // the accumulator AND skips this event's jump (the first event
            // after plug-in can carry an arbitrary position).
            // Use monotonic Instant to prevent NTP / clock adjustments from altering the gap.
            let now = std::time::Instant::now();
            let idle_reset = {
                let last = self.shared.reverse_last_move.lock().expect("reverse_move");
                last.map(|t| {
                    now.duration_since(t).as_millis() as u64 > Self::REVERSE_RESET_AFTER_MS
                })
                .unwrap_or(false)
            };
            let mut accum = if idle_reset {
                0
            } else {
                self.shared.reverse_move_accum_px.load(Ordering::SeqCst)
            };
            {
                let mut last_pos = self.shared.reverse_last_pos.lock().expect("reverse_pos");
                if !idle_reset {
                    if let Some((lx, ly)) = *last_pos {
                        accum += (x - lx).abs() as i64 + (y - ly).abs() as i64;
                    }
                }
                *last_pos = Some((x, y));
            }
            self.shared
                .reverse_move_accum_px
                .store(accum, Ordering::SeqCst);
            *self.shared.reverse_last_move.lock().expect("reverse_move") = Some(now);

            // Multi-neighbor hub fix: when acting as Target AND local owner
            // (already took over local pointer), do not trap the user inside
            // maybe_auto_reverse if moving toward a DIFFERENT live neighbor edge.
            let reverse_local_owner = self
                .shared
                .reverse_local_owner
                .load(std::sync::atomic::Ordering::SeqCst);
            let switch_to_other_neighbor = reverse_local_owner
                && self.policy_edge_str().is_none()
                && !self.is_input_outbound_blocked()
                && self
                    .approaching_topology_neighbor(x, y, dx, dy, width, height)
                    .is_some_and(|(_, p)| tunnel_peer.as_deref() != Some(p.as_str()));
            if switch_to_other_neighbor {
                self.reset_reverse_arming_state();
            } else {
                self.maybe_auto_reverse(x, y, dx, dy, width, height);
                return Ok((None, self.input_engine_seat()));
            }
        }
        // Guard: If the network input channel is not connected and we are not in grace period, never allow crossing into Remote seat.
        let in_grace = {
            let dl = self
                .shared
                .input_reconnect_deadline
                .lock()
                .expect("deadline");
            dl.map(|d| std::time::Instant::now() < d).unwrap_or(false)
        };
        let seat_before_guards = self.input_engine_seat();
        if seat_before_guards == CursorSeat::Local && self.is_input_outbound_blocked() {
            return Ok((None, CursorSeat::Local));
        }
        let policy_edge = self.policy_edge_str();
        // Multi-neighbor topology hub: while in the Local seat with no legacy
        // single-edge override, switch the pre-armed outbound channel/grant to
        // whichever live neighbor edge `(x, y)` is approaching.
        if !in_grace
            && !session_drives_this_node_ctrl
            && seat_before_guards == CursorSeat::Local
            && policy_edge.is_none()
        {
            if let Some((approach_edge, approach_peer)) =
                self.approaching_topology_neighbor(x, y, dx, dy, width, height)
            {
                *self
                    .shared
                    .preferred_roam_target
                    .lock()
                    .expect("preferred_roam_target") = Some((approach_edge, approach_peer.clone()));
                let tunnel_other = tunnel_peer
                    .as_deref()
                    .is_some_and(|p| p != approach_peer.as_str());
                let chan_other = self
                    .shared
                    .input_out_peer
                    .lock()
                    .expect("input_out_peer")
                    .as_ref()
                    .is_some_and(|p| p != &approach_peer);
                if tunnel_other || chan_other {
                    if self.kick_attach(&approach_peer) {
                        self.trace_input(
                            "attach_kick",
                            format!(
                                "multi-neighbor switch -> {approach_peer} edge={approach_edge:?}"
                            ),
                        );
                        let rt = tokio::runtime::Handle::try_current()
                            .ok()
                            .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
                        if let Some(handle) = rt {
                            let node = self.clone_handle();
                            handle.spawn(async move {
                                if node.active_tunnel_role().is_some() {
                                    let _ = node
                                        .input_tunnel_release(Some("switching topology edge"))
                                        .await;
                                }
                                if let Err(e) = node
                                    .input_tunnel_attach(
                                        &approach_peer.to_string(),
                                        Some(approach_edge),
                                        None,
                                        None,
                                    )
                                    .await
                                {
                                    tracing::debug!(
                                        peer = %approach_peer,
                                        %e,
                                        "multi-neighbor switch attach failed"
                                    );
                                }
                                node.shared
                                    .input_attaching
                                    .store(false, std::sync::atomic::Ordering::SeqCst);
                            });
                        } else {
                            self.shared
                                .input_attaching
                                .store(false, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    return Ok((None, CursorSeat::Local));
                }
            }
        }
        if !self.input_channel_open_sync() && !in_grace {
            {
                let remote = self.input_engine_seat() == CursorSeat::Remote;
                if remote {
                    // Transient, NOT a session end: a pending takeover's
                    // pre-armed grant must survive (CI m3_11).
                    self.rescue_seat_to_local(false);
                }
            }
            // Self-heal: the watcher reconnects on its own tick, but a push
            // landing inside that gap is silently eaten — the user experiences
            // "occasionally can't cross". Kick a dial right here (deduped by
            // the input_dialing CAS inside open_input) so the NEXT push
            // crosses instead of vanishing.
            if !self.shared.input_dialing.load(Ordering::SeqCst) {
                let peer = self.reconnect_target_peer();
                if let Some(peer) = peer {
                    let rt = tokio::runtime::Handle::try_current()
                        .ok()
                        .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
                    if let Some(handle) = rt {
                        let node = self.clone_handle();
                        handle.spawn(async move {
                            if let Err(e) = node.open_input(&peer).await {
                                tracing::debug!(%peer, %e, "crossing-guard self-heal dial failed");
                            }
                        });
                    }
                }
            }
            return Ok((None, CursorSeat::Local));
        }

        // Ghost-roam guard: a channel WITHOUT a Controller grant must not
        // enter remote roaming. The persistent channel survives session
        // releases, so after the peer's Leave (or any grant end) the next
        // physical edge push would otherwise cross into Remote with no
        // authorization: the physical mouse dissociates, deltas ship to the
        // peer over the leftover channel, and the watcher reconcile skipped
        // rescuing because "the channel is open" (production 2026-11-11
        // 23:47:46, both engines stranded Remote, both mice frozen).
        //
        // The missing grant is repaired HERE, on the push itself, the same
        // way the (production-dead) evaluate_cursor_crossing auto-link used
        // to: spawn input_tunnel_attach. It pre-arms the Controller grant
        // synchronously before its first await, so the very next event
        // passes this guard and roams; this push stays local — one dead
        // push instead of an unauthenticated roam or a freeze.
        //
        // ADR-138 session exemption: a session this node CONTROLS (role not
        // receiving) is its own authorization — the session controller's
        // deltas are the session's input stream (m6_10: guarding them
        // dead-ended the session mouse, the "Windows mouse cannot control
        // the Mac" bug class).
        if !in_grace
            && !session_drives_this_node_ctrl
            && self.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Controller)
        {
            {
                if self.input_engine_seat() == CursorSeat::Remote {
                    // Transient, NOT a session end — and this branch only
                    // runs when no grant exists at all.
                    self.rescue_seat_to_local(false);
                }
            }
            // Attach-kick debounce: the hook feeds this path up to 1000 Hz.
            // One kick per second is plenty (the pre-arm lands in ms) and a
            // storm would overwrite the just-pre-armed session — the resp of
            // a dropped pre-arm dead-ends the takeover (CI m3_11 class).
            // Monotonic Instant, not wall clock: an NTP step must not stall
            // the rescue.
            let now = std::time::Instant::now();
            let due = {
                let mut last = self.shared.input_attach_kick_at.lock().expect("kick_at");
                let due = last
                    .map(|t| now.duration_since(t) > std::time::Duration::from_millis(1000))
                    .unwrap_or(true);
                if due {
                    *last = Some(now);
                }
                due
            };
            if due {
                if let Some((peer, edge_opt)) = self.configured_roaming_target() {
                    if self.kick_attach(&peer) {
                        self.trace_input(
                            "attach_kick",
                            format!("ghost-roam guard pre-arm -> {peer} edge={edge_opt:?}"),
                        );
                        let rt = tokio::runtime::Handle::try_current()
                            .ok()
                            .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
                        if let Some(handle) = rt {
                            let node = self.clone_handle();
                            handle.spawn(async move {
                                if let Err(e) = node
                                    .input_tunnel_attach(&peer.to_string(), edge_opt, None, None)
                                    .await
                                {
                                    tracing::debug!(%peer, %e, "ghost-roam guard attach kick failed");
                                }
                                node.shared
                                    .input_attaching
                                    .store(false, std::sync::atomic::Ordering::SeqCst);
                            });
                        } else {
                            self.shared
                                .input_attaching
                                .store(false, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                }
            }
            return Ok((None, CursorSeat::Local));
        }

        let current_peer = self.shared.input_peer.lock().expect("input_peer").clone();
        let current_remote_masks = if seat_before_guards == CursorSeat::Remote {
            current_peer.as_ref().map(|p| self.remote_topology_masks(p))
        } else {
            None
        };

        let crossing_modifier = crate::store::CrossingModifier::from_u8(
            self.shared
                .input_crossing_modifier
                .load(std::sync::atomic::Ordering::Acquire),
        );
        let (
            edge,
            remote_hop,
            mut events,
            engine_seat_before,
            current_seat,
            local_pos,
            rem_pos_after,
            lmb_down,
            active_edge,
        ) = {
            let mut server = self.shared.input_engine.lock().expect("engine");
            let engine_seat_before = server.seat();
            server.resize(width, height);
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            let policy_edge_opt = policy_edge.as_deref().and_then(|e| {
                let se = e.parse::<tetherly_core::ScreenEdge>().ok()?;
                let de: DisplayEdge = se.into();
                if layout
                    .neighbors
                    .get(&de)
                    .is_some_and(|n| embedded_rd_peer.as_deref() == Some(n.peer_id.as_str()))
                {
                    None
                } else {
                    Some(se)
                }
            });
            let active_edge = if let Some(se) = policy_edge_opt {
                se
            } else {
                current_peer
                    .as_ref()
                    .and_then(|p| {
                        let p_str = p.to_string();
                        layout.neighbors.iter().find_map(|(e, n)| {
                            if n.peer_id == p_str {
                                Some((*e).into())
                            } else {
                                None
                            }
                        })
                    })
                    .or_else(|| {
                        [
                            DisplayEdge::Left,
                            DisplayEdge::Right,
                            DisplayEdge::Top,
                            DisplayEdge::Bottom,
                        ]
                        .into_iter()
                        .find(|e| {
                            layout.neighbors.get(e).is_some_and(|n| {
                                embedded_rd_peer.as_deref() != Some(n.peer_id.as_str())
                            })
                        })
                        .map(Into::into)
                    })
                    .unwrap_or(tetherly_core::ScreenEdge::Right)
            };
            server.set_edge(active_edge);
            let cfg = layout.config;
            drop(layout);
            server.set_tb_redundancy_band(
                cfg.redundancy_band_px,
                cfg.slow_dwell_ms,
                cfg.fast_push_delta_px,
            );
            server.set_entry_return_grace(std::time::Duration::from_millis(
                cfg.entry_return_grace_ms as u64,
            ));
            server.set_remote_speed_percent(cfg.remote_speed_percent);
            if server.seat() == CursorSeat::Remote {
                if let Some((ret_mask, hop_mask, local_ret, screen_opt)) = current_remote_masks {
                    server.set_remote_topology_edges(None, ret_mask, hop_mask, local_ret);
                    if screen_opt.is_some() {
                        server.set_remote_screen(screen_opt);
                    }
                }
            }
            let (target_x, target_y) = match active_edge {
                tetherly_core::ScreenEdge::Right
                    if (x >= width.saturating_sub(2) && dx >= 0)
                        || (x >= width.saturating_sub(8) && dx > 0) =>
                {
                    (width, y)
                }
                tetherly_core::ScreenEdge::Bottom
                    if (y >= height.saturating_sub(2) && dy >= 0)
                        || (y >= height.saturating_sub(8) && dy > 0) =>
                {
                    (x, height)
                }
                tetherly_core::ScreenEdge::Top if (y <= 2 && dy <= 0) || (y <= 8 && dy < 0) => {
                    (x, 0)
                }
                tetherly_core::ScreenEdge::Left if (x <= 2 && dx <= 0) || (x <= 8 && dx < 0) => {
                    (0, y)
                }
                _ => (x, y),
            };
            let near_active_edge = match active_edge {
                tetherly_core::ScreenEdge::Right => {
                    target_x >= width || x >= width.saturating_sub(8)
                }
                tetherly_core::ScreenEdge::Left => target_x <= 0 || x <= 8,
                tetherly_core::ScreenEdge::Top => target_y <= 0 || y <= 8,
                tetherly_core::ScreenEdge::Bottom => {
                    target_y >= height || y >= height.saturating_sub(8)
                }
            };
            let corner_lock_active = cfg.corner_lock_size_px > 0
                && width.min(height) >= (cfg.corner_lock_size_px as i32).saturating_mul(3);
            let block_local_cross = server.seat() == CursorSeat::Local
                && near_active_edge
                && ((corner_lock_active
                    && tetherly_core::TopologyValidator::is_in_corner_zone(
                        x,
                        y,
                        width as u32,
                        height as u32,
                        cfg.corner_lock_size_px,
                    ))
                    || (crossing_modifier != crate::store::CrossingModifier::None
                        && !crate::platform::is_crossing_modifier_held(crossing_modifier)));
            let edge = if block_local_cross {
                None
            } else {
                server.local_move_delta(target_x, target_y, dx, dy)
            };
            let remote_hop = server.take_remote_hop();
            if let Some(e) = edge {
                tracing::info!(
                    hook_x = x, hook_y = y, edge = ?e,
                    "engine crossing fired"
                );
                let (rx, ry) = server.remote_pos();
                let ret = match (server.seat(), server.last_return_diag()) {
                    (CursorSeat::Local, Some(d)) => {
                        let relay_armed = self.is_keyboard_armed();
                        tracing::info!(
                            elapsed_ms = d.elapsed_ms,
                            peak_depth = d.peak_depth,
                            push = d.push,
                            required_push = d.required_push,
                            away_px = d.away_px,
                            toward_px = d.toward_px,
                            events = d.events,
                            max_toward = d.max_toward,
                            relay_armed,
                            "engine return to local"
                        );
                        format!(
                            " return elapsed_ms={} peak_depth={} push={}/{} away={} toward={} events={} max_toward={} relay={}",
                            d.elapsed_ms,
                            d.peak_depth,
                            d.push,
                            d.required_push,
                            d.away_px,
                            d.toward_px,
                            d.events,
                            d.max_toward,
                            relay_armed
                        )
                    }
                    _ => String::new(),
                };
                self.trace_input(
                    "crossing",
                    format!("edge={e:?} hook=({x},{y}) delta=({dx},{dy}) rem=({rx},{ry}){ret}"),
                );
            }
            (
                edge,
                remote_hop,
                server.drain(),
                engine_seat_before,
                server.seat(),
                server.local_pos(),
                server.remote_pos(),
                (server.buttons_down() & tetherly_core::BTN_LEFT) != 0,
                active_edge,
            )
        };

        if let Some((exit_edge_on_cur, exit_rem_x, exit_rem_y)) = remote_hop {
            self.handle_remote_hop(
                current_peer,
                exit_edge_on_cur,
                exit_rem_x,
                exit_rem_y,
                events,
                lmb_down,
            )?;
            return Ok((edge, self.input_engine_seat()));
        }

        let entered_remote =
            engine_seat_before != CursorSeat::Remote && current_seat == CursorSeat::Remote;
        let exited_remote =
            engine_seat_before == CursorSeat::Remote && current_seat == CursorSeat::Local;
        let prev_seat = *self.shared.input_seat.lock().expect("seat");
        if entered_remote {
            // Configure exact remote exit masks, return edges, and proportional
            // offset mapping immediately upon entering Remote so multi-hop works
            // from the very first motion event.
            if let Some(target_peer) = current_peer
                .clone()
                .or_else(|| self.configured_roaming_target().map(|(id, _)| id))
            {
                let crossed = edge.unwrap_or(active_edge);
                let crossed_display: DisplayEdge = crossed.into();
                let (local_display, neighbor_opt) = {
                    let layout = self.shared.topology_layout.lock().expect("topology_layout");
                    (
                        layout.display,
                        layout.neighbors.get(&crossed_display).cloned(),
                    )
                };
                let remote_display = self
                    .shared
                    .peer_topologies
                    .lock()
                    .expect("peer_topologies")
                    .get(target_peer.as_str())
                    .map(|p| p.display);
                let fallback_entry = neighbor_opt
                    .as_ref()
                    .map(|n| n.peer_edge.into())
                    .unwrap_or_else(|| crossed.opposite());
                let (ret_mask, hop_mask, local_ret, screen_opt) =
                    self.remote_topology_masks(&target_peer);
                let override_rem = neighbor_opt.zip(remote_display).map(|(n, rd)| {
                    let (ex, ey) = map_edge_exit_to_entry(
                        &local_display,
                        crossed_display,
                        (
                            x.clamp(0, width.saturating_sub(1)),
                            y.clamp(0, height.saturating_sub(1)),
                        ),
                        &rd,
                        n.peer_edge,
                        n.offset,
                    );
                    (
                        Self::px_to_screen_units(ex, rd.width),
                        Self::px_to_screen_units(ey, rd.height),
                    )
                });
                {
                    let mut server = self.shared.input_engine.lock().expect("engine");
                    server.set_remote_topology_edges(
                        Some(fallback_entry),
                        ret_mask,
                        hop_mask,
                        local_ret,
                    );
                    if screen_opt.is_some() {
                        server.set_remote_screen(screen_opt);
                    }
                    if let Some((rx, ry)) = override_rem {
                        server.set_remote_pos(rx, ry);
                    }
                }
                if let Some((rx, ry)) = override_rem {
                    for ev in &mut events {
                        if let InputKind::Move { x: mx, y: my } = &mut ev.kind {
                            *mx = rx;
                            *my = ry;
                        }
                    }
                }
            }
        }
        if current_seat == CursorSeat::Remote {
            if entered_remote {
                // Deskflow OSXScreen::leave & MSWindowsComputer::leave
                // alignment — park the physical cursor at screen CENTER on
                // entering Remote, on every platform:
                // 1) macOS: WindowServer enforces cursor visibility over the
                //    Menu Bar (y = 0) and Dock (y = height - 1), refusing
                //    hide requests at display boundaries; center sits in
                //    neutral content space.
                // 2) Windows: per-batch roaming recenter anchors the delta
                //    chain at center anyway, and a center park means the
                //    entry state equals the steady state (no first-batch
                //    pull-off); parking at the shared edge instead is what
                //    stranded the delta chain at saturation (v0.2.8 limit
                //    cycle).
                // 3) Warp BEFORE arming input capture / dissociating — but
                //    on Windows hide the system cursors FIRST (v0.2.33), or
                //    the arrow paints at center for the ~6ms the hide takes.
                let (pw, ph) = crate::platform::cached_screen_size();
                self.enter_remote_seat_capture(
                    pw.max(1) / 2,
                    ph.max(1) / 2,
                    Self::CURSOR_HIDE_AROUND_WARPS,
                );
            } else if !self.is_keyboard_armed() {
                self.arm_input_capture();
            }
        }

        if let Err(e) = self.send_input_events(events, "drive_delta") {
            let in_grace = {
                let dl = self
                    .shared
                    .input_reconnect_deadline
                    .lock()
                    .expect("deadline");
                dl.map(|d| std::time::Instant::now() < d).unwrap_or(false)
            };
            let is_channel_loss =
                !self.input_channel_open_sync() || e.to_string().contains("closed");
            if is_channel_loss {
                if !in_grace {
                    if self.input_engine_seat() == CursorSeat::Remote {
                        // Transient, NOT a session end: a pending takeover's
                        // pre-armed grant must survive (CI m3_11).
                        self.rescue_seat_to_local(false);
                    }
                    return Err(e);
                }
            } else {
                tracing::warn!(%e, "input queue full on drive_delta; keeping seat");
                if !in_grace && entered_remote && self.input_engine_seat() == CursorSeat::Remote {
                    self.rescue_seat_to_local(false);
                    return Err(e);
                }
            }
        }

        if Some(current_seat) != prev_seat {
            *self.shared.input_seat.lock().expect("seat") = Some(current_seat);
            let peer = self
                .shared
                .input_peer
                .lock()
                .expect("input_peer")
                .as_ref()
                .map(|p| p.to_string());
            let seat_str = match current_seat {
                CursorSeat::Local => "local",
                CursorSeat::Remote => "remote",
            };
            self.trace_input(
                "seat",
                format!(
                    "{} -> {seat_str} peer={}",
                    match prev_seat {
                        Some(CursorSeat::Remote) => "remote",
                        Some(CursorSeat::Local) => "local",
                        None => "none",
                    },
                    peer.as_deref().unwrap_or("none")
                ),
            );
            self.emit(UiEvent::input_seat_changed(seat_str, true, peer));
        }

        if exited_remote {
            // The roaming control stint is over (sustained-push return);
            // the tunnel grant must die with it or the stale Target role
            // hijacks every local mouse event into the reverse-arming
            // branch and the normal edge crossing never runs again
            // (production 2026-11-11).
            //
            // ONLY a stint this node STARTED with its own drive-path
            // crossing counts. While being controlled, the target's
            // engine also sits in Remote (`resume_remote`), and the
            // takeover attach opens the outbound channel before the resp
            // lands — an engine oscillation there passed the channel
            // check and killed the just-pre-armed grant (CI m3_11
            // 2026-11-11: "roaming returned to local seat" right after
            // "attach: pre-armed").
            *self.shared.input_wheel_rem.lock().expect("wheel_rem") = (0.0, 0.0);
            let mut return_pos = local_pos;
            let crossed = edge.unwrap_or(active_edge);
            let crossed_display: DisplayEdge = crossed.into();
            let (local_display, neighbor_opt) = {
                let layout = self.shared.topology_layout.lock().expect("topology_layout");
                (
                    layout.display,
                    layout.neighbors.get(&crossed_display).cloned(),
                )
            };
            if let Some(n) = neighbor_opt {
                if n.offset != 0 || n.peer_edge != crossed_display.opposite() {
                    let remote_display = self
                        .shared
                        .peer_topologies
                        .lock()
                        .expect("peer_topologies")
                        .get(&n.peer_id)
                        .map(|p| p.display);
                    if let Some(rd) = remote_display {
                        let (ex, ey) = map_edge_exit_to_entry(
                            &rd,
                            n.peer_edge,
                            (
                                Self::screen_units_to_px(rem_pos_after.0, rd.width),
                                Self::screen_units_to_px(rem_pos_after.1, rd.height),
                            ),
                            &local_display,
                            crossed_display,
                            -n.offset,
                        );
                        let (lx, ly) = match crossed {
                            tetherly_core::ScreenEdge::Left | tetherly_core::ScreenEdge::Right => {
                                (return_pos.0, ey.clamp(0, height.saturating_sub(1)))
                            }
                            tetherly_core::ScreenEdge::Top | tetherly_core::ScreenEdge::Bottom => {
                                (ex.clamp(0, width.saturating_sub(1)), return_pos.1)
                            }
                        };
                        return_pos = (lx, ly);
                        self.shared
                            .input_engine
                            .lock()
                            .expect("engine")
                            .set_local_pos(lx, ly);
                    }
                }
            }
            let own_stint = self
                .shared
                .roaming_own_crossing
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            let release_grant = own_stint && self.input_channel_open_sync();
            self.end_remote_roaming_stint(
                return_pos.0,
                return_pos.1,
                release_grant,
                Self::CURSOR_HIDE_AROUND_WARPS,
            );
        } else if entered_remote {
            // The drive path crossed INTO remote roaming: this node
            // started a controller stint with its own edge crossing.
            // Marks the engine return as a genuine stint end.
            *self.shared.input_wheel_rem.lock().expect("wheel_rem") = (0.0, 0.0);
            self.shared
                .roaming_own_crossing
                .store(true, std::sync::atomic::Ordering::SeqCst);
            // Becoming the controlled side: reset the push-back arming so
            // the next reverse takeover needs a fresh deliberate push.
            self.reset_reverse_arming_state();
        }
        // Activity accounting moved into `send_input_events` so every input
        // kind (not just mouse moves) counts as operator activity.
        Ok((edge, current_seat))
    }

    pub fn drive_input_key(&self, code: u16, down: bool) -> Result<(), CoreError> {
        // Snapshot peer platform + keymap preset and resolve the remapped VK
        // BEFORE locking `input_engine`, preserving the lock ordering documented
        // below (`input_peer` / `live` / `input_policy` before `input_engine`)
        // and avoiding `InputTunnelPolicy::default()` + `HashMap` allocations
        // on every keystroke.
        let peer_platform = self.input_peer_platform();
        let keymap_name = self.policy_keymap_name();
        let remapped_code =
            HotKeymapKind::resolve(keymap_name.as_deref(), peer_platform.as_deref()).remap_vk(code);

        let events = {
            let mut server = self.shared.input_engine.lock().expect("engine");
            if server.seat() != CursorSeat::Remote {
                return Ok(());
            }
            // Real keystroke while the sticky app-switch chord holds Alt:
            // commit the chord first so the overlay's Alt-up lands BEFORE
            // the keystroke — the user typing or pressing Esc must never
            // find the modifier still injected (a keystroke into the Alt+Tab
            // overlay does something entirely different from typing).
            let mut chord = self.shared.gesture_sticky_chord.lock().expect("chord");
            let mut chord_ups: Vec<(u64, u16)> = Vec::new();
            if chord.is_active() {
                let ups = chord.take_commit();
                let commit_base = server.next_seq();
                chord_ups = ups
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (commit_base + i as u64, s.code))
                    .collect();
                if let Some((last_seq, _)) = chord_ups.last() {
                    server.note_seq(*last_seq);
                } else {
                    server.note_seq(commit_base);
                }
            }
            let seq = server.next_seq();
            server.note_seq(seq);
            let mut events = Vec::with_capacity(chord_ups.len() + 1);
            for (s, c) in chord_ups {
                events.push(InputEvent::key(s, c, false, 0));
            }
            events.push(InputEvent::key(seq, remapped_code, down, 0));
            events
        };
        self.send_input_events(events, "drive_key")
    }

    pub fn drive_gesture_swipe(&self, direction: i8) -> Result<(), CoreError> {
        const GESTURE_LOG_THROTTLE_MS: u64 = 30_000;

        // The gesture the tap observed, in the same content-follows-fingers
        // convention the platform layer documents. `direction` 0 is the
        // vertical (Mission Control) swipe.
        let gesture = match direction {
            0 => tetherly_core::gesture_map::GestureId::Swipe4Up,
            d if d < 0 => tetherly_core::gesture_map::GestureId::Swipe4Left,
            _ => tetherly_core::gesture_map::GestureId::Swipe4Right,
        };

        // Lock order: every snapshot that takes another lock is read BEFORE
        // `input_engine`. `input_tunnel_status` holds `active_input_tunnel`
        // and then locks the engine, so reading the tunnel role under the
        // engine lock was an ABBA deadlock that froze the hook thread
        // (v0.2.49 review).
        let session_receiving = self
            .shared
            .remote_session
            .lock()
            .expect("remote_session")
            .as_ref()
            .is_some_and(|s| s.role.is_receiving());
        let tunnel_role = self.active_tunnel_role();
        let tunnel_target = tunnel_role == Some(tetherly_core::InputTunnelRole::Target);
        let target_platform = self.input_peer_platform().unwrap_or_default();
        let map = self.gesture_map();

        let events =
            {
                let mut server = self.shared.input_engine.lock().expect("engine");
                // Seat Remote alone is not enough: the CONTROLLED side is also in
                // the Remote seat. Suppress only the role where THIS node is the
                // one being driven — an ADR-138 receiving session or an input
                // tunnel with role=Target. Everything else in the Remote seat
                // (roaming tunnel, bare input channel, ADR-138 controlling) is a
                // controller by construction, because the dock-swipe tap only
                // fires while this node's capture hooks are armed for remote
                // roaming. Slot presence (tunnel/remote_session) is NOT the
                // source of truth here: a bare-channel controller (edge-crossing
                // roam without a tunnel session) owns no slot but still controls.
                if server.seat() != CursorSeat::Remote || session_receiving || tunnel_target {
                    let now = self.shared.clock.unix_ms();
                    let last = self
                        .shared
                        .gesture_swipe_last_ignored_ms
                        .load(std::sync::atomic::Ordering::Relaxed);
                    if now.saturating_sub(last) > GESTURE_LOG_THROTTLE_MS {
                        self.shared
                            .gesture_swipe_last_ignored_ms
                            .store(now, std::sync::atomic::Ordering::Relaxed);
                        tracing::info!(
                            direction,
                            gesture = gesture.as_str(),
                            seat = ?server.seat(),
                            tunnel_role = ?tunnel_role,
                            session_receiving,
                            "four-finger swipe ignored: this node is the controlled side"
                        );
                    }
                    return Ok(());
                }
                // Resolve through the gesture map: gesture → intent → raw VK
                // sequence for the target platform. Sequences are deliberately
                // OUTSIDE the keymap (mac_to_windows remaps Meta→Ctrl, which
                // would turn Win+Tab into a browser tab switch). Empty result =
                // the gesture is mapped to `none`; that is a configured no-op,
                // not an error.
                let action = map.action_for(gesture);
                let target_is_windows = !target_platform.to_ascii_lowercase().contains("mac")
                    && !target_platform.to_ascii_lowercase().contains("darwin")
                    && !target_platform.to_ascii_lowercase().contains("ios");
                let now_ms = self.shared.clock.unix_ms();
                // Sticky app-switch chord (macOS continuity semantics on a
                // Windows target): hold Alt, tap Tab per swipe, commit on
                // silence. Per-swipe full Alt+Tab sequences commit on EVERY
                // release (Alt-up is the Windows commit key), so consecutive
                // swipes bounce between two windows instead of walking the
                // cycle — production 2026-11-22. The chord lives only on the
                // Windows app-switch pair; every other action (and every other
                // target platform) falls back to the plain per-swipe sequence,
                // and any such swipe first COMMITS a held chord so the
                // interrupting gesture starts from a clean modifier state.
                // Gated on `app_switch_mode`: the default `per_swipe` keeps
                // the classic commit-every-swipe Alt+Tab; only `sticky_chord`
                // opts into the hold-and-tap shape.
                let sticky_mode =
                    map.app_switch_mode == tetherly_core::gesture_map::AppSwitchMode::StickyChord;
                let mut events: Vec<InputEvent> = Vec::new();
                let mut chord_advanced = false;
                if sticky_mode
                    && target_is_windows
                    && matches!(
                        action,
                        tetherly_core::gesture_map::GestureAction::AppSwitchNext
                            | tetherly_core::gesture_map::GestureAction::AppSwitchPrev
                    )
                {
                    let mut chord = self.shared.gesture_sticky_chord.lock().expect("chord");
                    let expired = chord.is_active()
                        && now_ms.saturating_sub(chord.last_swipe_ms)
                            >= tetherly_core::gesture_map::STICKY_CHORD_SILENCE_MS;
                    if expired {
                        // Silence window elapsed: commit first, then this swipe
                        // starts a fresh chord.
                        let ups = chord.take_commit();
                        let commit_base = server.next_seq();
                        events.extend(ups.iter().enumerate().map(|(i, s)| {
                            InputEvent::key(commit_base + i as u64, s.code, s.down, 0)
                        }));
                        if let Some(last) = events.last() {
                            server.note_seq(last.seq);
                        }
                    }
                    let (steps, advanced) =
                        tetherly_core::gesture_map::sticky_chord_steps(&mut chord, action, now_ms);
                    chord_advanced = advanced;
                    let step_base = server.next_seq();
                    events.extend(
                        steps
                            .iter()
                            .enumerate()
                            .map(|(i, s)| InputEvent::key(step_base + i as u64, s.code, s.down, 0)),
                    );
                    if events.is_empty() {
                        server.note_seq(step_base);
                    } else {
                        server.note_seq(events.last().unwrap().seq);
                    }
                } else {
                    // Non-chord path: a held chord must not survive an
                    // interrupting gesture (e.g. a mapped desktop switch while
                    // the overlay is up) — commit it, then run the plain
                    // sequence.
                    let mut chord = self.shared.gesture_sticky_chord.lock().expect("chord");
                    if chord.is_active() {
                        let ups = chord.take_commit();
                        let commit_base = server.next_seq();
                        events.extend(ups.iter().enumerate().map(|(i, s)| {
                            InputEvent::key(commit_base + i as u64, s.code, s.down, 0)
                        }));
                        if let Some(last) = events.last() {
                            server.note_seq(last.seq);
                        }
                    }
                    let steps = map.sequence_for(gesture, &target_platform);
                    let base = server.next_seq();
                    events.extend(
                        steps
                            .iter()
                            .enumerate()
                            .map(|(i, s)| InputEvent::key(base + i as u64, s.code, s.down, 0)),
                    );
                    if events.is_empty() {
                        server.note_seq(base);
                    } else {
                        server.note_seq(events.last().unwrap().seq);
                    }
                }
                tracing::info!(
                    gesture = gesture.as_str(),
                    action = action.as_str(),
                    target_platform = %target_platform,
                    events = events.len(),
                    chord_sticky = chord_advanced,
                    "four-finger swipe resolved via gesture map"
                );
                events
            };
        let len = events.len();
        if len == 0 {
            return Ok(());
        }
        if let Err(e) = self.send_input_events(events, "gesture_app_switch") {
            tracing::warn!(direction, error = %e, "four-finger swipe gesture failed to send");
            return Err(e);
        }
        tracing::info!(
            direction,
            events = len,
            "four-finger swipe forwarded as remote gesture"
        );
        Ok(())
    }

    /// The active gesture→intent map. Config override when the user (or the
    /// UI) has saved one, otherwise the defaults that mirror macOS trackpad
    /// semantics.
    pub fn gesture_map(&self) -> tetherly_core::gesture_map::GestureMap {
        self.shared.gesture_map.lock().expect("gesture_map").clone()
    }

    /// Replace the gesture→intent table wholesale and persist it. Persist
    /// FIRST, swap second (same order as `set_input_policy`): a failed disk
    /// write rejects the whole PATCH and leaves memory and file consistent
    /// on the old table. A held sticky chord from the previous table is
    /// committed out (best-effort Alt-up while the outbound channel is
    /// still alive — leaving the Windows overlay up over a mode flip is
    /// worse than one late commit; if the channel is already gone the state
    /// is still cleared, which is what matters).
    pub fn set_gesture_map(
        &self,
        map: tetherly_core::gesture_map::GestureMap,
    ) -> Result<(), CoreError> {
        let held_ups = {
            let mut chord = self.shared.gesture_sticky_chord.lock().expect("chord");
            if chord.is_active() {
                Some(chord.take_commit())
            } else {
                None
            }
        };
        if let Some(ups) = held_ups.filter(|u| !u.is_empty()) {
            let events = {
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
            };
            if let Err(e) = self.send_input_events(events, "gesture_chord_mode_flip") {
                tracing::debug!(error = %e, "chord commit on mode flip not delivered (channel gone)");
            }
        }
        crate::store::save_gesture_map(&self.shared.cfg.data_dir, &map)
            .map_err(|e| CoreError::File(format!("failed to save gesture_map.json: {e}")))?;
        *self.shared.gesture_map.lock().expect("gesture_map") = map;
        Ok(())
    }

    /// Push a physical mouse-button observation to the remote seat. No-op
    /// while the seat is local (the engine gates the same way).
    pub fn drive_input_button(&self, mask: u8, down: bool) -> Result<(), CoreError> {
        if mask & tetherly_core::BTN_LEFT != 0 {
            // v0.2.89 cross-screen file drag: observe every physical LMB
            // edge (both seats) before the remote-only gate below.
            let seat = self.shared.input_engine.lock().expect("engine").seat();
            self.drag_handoff_on_lmb(seat, down);
        }
        let events = {
            let mut server = self.shared.input_engine.lock().expect("engine");
            if server.seat() != CursorSeat::Remote {
                return Ok(());
            }
            // A real click while the sticky app-switch chord holds Alt:
            // commit first (Alt-up before the click), or the click lands on
            // the Alt+Tab overlay instead of the target the user sees.
            let mut chord = self.shared.gesture_sticky_chord.lock().expect("chord");
            let mut chord_ups: Vec<(u64, u16)> = Vec::new();
            if chord.is_active() {
                let ups = chord.take_commit();
                let commit_base = server.next_seq();
                chord_ups = ups
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (commit_base + i as u64, s.code))
                    .collect();
                if let Some((last_seq, _)) = chord_ups.last() {
                    server.note_seq(*last_seq);
                } else {
                    server.note_seq(commit_base);
                }
            }
            self.note_reverse_physical_activity();
            server.note_button(mask, down);
            let seq = server.next_seq();
            server.note_seq(seq);
            let mut events: Vec<InputEvent> = chord_ups
                .into_iter()
                .map(|(s, c)| InputEvent::key(s, c, false, 0))
                .collect();
            events.push(InputEvent::button(seq, mask, down));
            events
        };
        self.shared.input_tx_buttons.fetch_add(1, Ordering::SeqCst);
        self.trace_input(
            "push_button",
            format!(
                "mask={mask} down={down} seq={}",
                events.first().map(|e| e.seq).unwrap_or(0)
            ),
        );
        self.send_input_events(events, "drive_button")
    }

    /// Push a physical wheel observation to the remote seat.
    pub fn drive_input_wheel(&self, dx: i16, dy: i16) -> Result<(), CoreError> {
        let speed = self.policy_wheel_speed();
        let events = {
            let mut server = self.shared.input_engine.lock().expect("engine");
            if server.seat() != CursorSeat::Remote {
                return Ok(());
            }
            self.note_reverse_physical_activity();
            let (scaled_dx, scaled_dy) = {
                let mut rem = self.shared.input_wheel_rem.lock().expect("wheel_rem");
                (
                    Self::scale_remote_wheel_with_rem(dx, speed, &mut rem.0),
                    Self::scale_remote_wheel_with_rem(dy, speed, &mut rem.1),
                )
            };
            if scaled_dx == 0 && scaled_dy == 0 {
                return Ok(());
            }
            let seq = server.next_seq();
            server.note_seq(seq);
            vec![InputEvent::wheel(seq, scaled_dx, scaled_dy)]
        };
        self.send_input_events(events, "drive_wheel")
    }

    pub fn input_engine_seat(&self) -> CursorSeat {
        self.shared.input_engine.lock().expect("engine").seat()
    }

    /// Per-batch roaming recenter decision for the capture worker (Deskflow
    /// MSWindowsComputer::onMouseMove alignment): while roaming the Remote
    /// seat, every consumed motion batch pulls the physical cursor back to
    /// screen center. The delta chain — anchored at the warp target by the
    /// echo gate — then always measures genuine hand motion from center and
    /// can never saturate at a screen boundary: the controller's hand and
    /// the remote cursor own independent positions. Seat-scoped: Local
    /// movement owns the whole screen and is never recentred. The caller
    /// executed the warp through `warp_mouse_position`, whose echo is
    /// swallowed with the baseline anchored at the target (replayed in the
    /// platform warp-echo tests). Production callers are the Windows hook and,
    /// since §231, the macOS tap (both measure position deltas); the method
    /// stays seat-agnostic so the decision logic is unit-testable anywhere.
    #[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
    pub fn roaming_recenter_target(&self, width: i32, height: i32) -> Option<(i32, i32)> {
        if self.input_engine_seat() != CursorSeat::Remote {
            return None;
        }
        Some(crate::platform::roaming_recenter_target(width, height))
    }

    /// The engine's parked local cursor position (pixels). Used by tests to
    /// assert the Deskflow-style proportional return landing.
    pub fn input_engine_local_pos(&self) -> (i32, i32) {
        self.shared.input_engine.lock().expect("engine").local_pos()
    }
}

/// Zero-allocation hot-path equivalent of
/// `InputTunnelPolicy::resolved_keymap_profile(...).remap_vk(code)` used on
/// every keystroke in `Node::drive_input_key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotKeymapKind {
    Identity,
    MacToWindows,
    WindowsToMac,
}

impl HotKeymapKind {
    fn resolve(keymap_name: Option<&str>, peer_platform: Option<&str>) -> Self {
        let Some(raw) = keymap_name else {
            return Self::Identity;
        };
        if raw == "auto" {
            let Some(peer_os) = peer_platform else {
                return Self::Identity;
            };
            let peer_fam = platform_family_fast(peer_os);
            let host_fam = platform_family_fast(std::env::consts::OS);
            if peer_fam >= 3 || peer_fam == host_fam {
                return Self::Identity;
            }
            #[cfg(target_os = "macos")]
            {
                return Self::MacToWindows;
            }
            #[cfg(windows)]
            {
                return Self::WindowsToMac;
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                return Self::Identity;
            }
        }
        let trimmed = raw.trim();
        if matches_preset_ci(trimmed, "mac_to_windows")
            || matches_preset_ci(trimmed, "mac_to_win")
            || matches_preset_ci(trimmed, "m2w")
            || matches_preset_ci(trimmed, "mac2win")
        {
            return Self::MacToWindows;
        }
        if matches_preset_ci(trimmed, "windows_to_mac")
            || matches_preset_ci(trimmed, "win_to_mac")
            || matches_preset_ci(trimmed, "w2m")
            || matches_preset_ci(trimmed, "win2mac")
        {
            return Self::WindowsToMac;
        }
        Self::Identity
    }

    #[inline]
    fn remap_vk(self, vk: u16) -> u16 {
        match self {
            Self::Identity => vk,
            Self::MacToWindows | Self::WindowsToMac => match vk {
                tetherly_core::VK_LWIN => tetherly_core::VK_LCONTROL,
                tetherly_core::VK_RWIN => tetherly_core::VK_RCONTROL,
                tetherly_core::VK_CONTROL | tetherly_core::VK_LCONTROL => tetherly_core::VK_LWIN,
                tetherly_core::VK_RCONTROL => tetherly_core::VK_RWIN,
                other => other,
            },
        }
    }
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn platform_family_fast(os: &str) -> u8 {
    if contains_ascii_ci(os, "android") {
        3
    } else if contains_ascii_ci(os, "ios")
        || contains_ascii_ci(os, "iphone")
        || contains_ascii_ci(os, "ipad")
    {
        4
    } else if contains_ascii_ci(os, "mac") || contains_ascii_ci(os, "darwin") {
        0
    } else if contains_ascii_ci(os, "win") {
        1
    } else {
        2
    }
}

#[inline]
fn matches_preset_ci(input: &str, preset_lower_snake: &str) -> bool {
    let a = input.as_bytes();
    let b = preset_lower_snake.as_bytes();
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(&x, &y)| {
            let norm = if x == b'-' {
                b'_'
            } else {
                x.to_ascii_lowercase()
            };
            norm == y
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_keymap_matches_policy_resolved_profile_across_presets_and_platforms() {
        let presets: [Option<&str>; 12] = [
            None,
            Some("auto"),
            Some("identity"),
            Some("mac_to_windows"),
            Some("mac-to-win"),
            Some("M2W"),
            Some("mac2win"),
            Some("windows_to_mac"),
            Some("win-to-mac"),
            Some("W2M"),
            Some("win2mac"),
            Some("unknown"),
        ];
        let peers: [Option<&str>; 6] = [
            None,
            Some("windows"),
            Some("macos"),
            Some("linux"),
            Some("Android"),
            Some("iOS"),
        ];
        let vks = [
            tetherly_core::VK_LWIN,
            tetherly_core::VK_RWIN,
            tetherly_core::VK_CONTROL,
            tetherly_core::VK_LCONTROL,
            tetherly_core::VK_RCONTROL,
            0x41, // 'A'
            0xA0, // VK_LSHIFT
            0xA4, // VK_LMENU
        ];
        for preset in presets {
            let probe = InputTunnelPolicy {
                keymap: preset.map(str::to_string),
                ..InputTunnelPolicy::default()
            };
            for peer in peers {
                let expected = probe.resolved_keymap_profile(peer);
                let actual = HotKeymapKind::resolve(preset, peer);
                for &vk in &vks {
                    assert_eq!(
                        actual.remap_vk(vk),
                        expected.remap_vk(vk),
                        "mismatch for preset={preset:?} peer={peer:?} vk=0x{vk:02X}"
                    );
                }
            }
        }
    }
}
