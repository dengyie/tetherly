// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime `reverse` handlers split from `runtime/input.rs`.

use super::*;

impl Node {
    /// Clear all distance arming, dwell, and movement tracking state for auto-reverse.
    pub(crate) fn reset_reverse_arming_state(&self) {
        self.shared.reverse_move_accum_px.store(0, Ordering::SeqCst);
        // v0.2.27 zone gate: a fresh Target session starts with the cursor
        // parked at the entry edge (inside the reverse-trigger zone), so the
        // gate closes until an event proves the cursor entered the screen.
        self.shared
            .reverse_zone_dirty
            .store(false, Ordering::SeqCst);
        self.shared
            .reverse_local_owner
            .store(false, Ordering::SeqCst);
        *self.shared.reverse_last_move.lock().expect("reverse_move") = None;
        *self.shared.reverse_last_pos.lock().expect("reverse_pos") = None;
        *self.shared.reverse_arm_since.lock().expect("reverse_arm") = None;
        *self.shared.reverse_last_tick.lock().expect("reverse_tick") = None;
        *self
            .shared
            .reverse_pinned_touch
            .lock()
            .expect("reverse_pinned") = None;
    }

    /// The controller's Enter was applied: its first Move parks the cursor
    /// on this screen's shared edge (inside the reverse-trigger zone), so
    /// every arming state restarts and the zone gate closes until a
    /// physical event proves the cursor moved into the screen (v0.2.27
    /// semantics, anchored at the Enter instead of the accept since
    /// v0.2.31 — a pre-arm accept has no parked cursor yet).
    pub(crate) fn note_controller_entered(&self) {
        // v0.2.34: the controller's injected events bypass the local tap,
        // so the idle hide from the last Leave is revealed here.
        let (vis, cap, idle) = crate::platform::cursor_visibility_state();
        crate::platform::reveal_idle_hidden_cursor();
        // v0.2.37: a controller driving this screen means this node is not
        // roaming anywhere — drop any capture a takeover demotion left armed
        // and force the arrow image (a cursor shield's blank NSCursor
        // survived the demotion, so the Windows-driven cursor entered the
        // Mac menu bar invisible; production 2026-11-13 18:34:53).
        self.disarm_input_capture();
        crate::platform::restore_arrow_cursor();
        // v0.2.40: the reveal is Deskflow OSXScreen::showCursor (one main-
        // display show + re-associate); `vis_after` is diagnostics only.
        let (vis_after, _, _) = crate::platform::cursor_visibility_state();
        self.trace_input(
            "cursor_reveal",
            format!(
                "controller entered visible={vis}->{vis_after} capture_hidden={cap} idle_hidden={idle}"
            ),
        );
        self.reset_reverse_arming_state();
        self.trace_input("zone_gate", "close: controller entered");
    }

    /// The controller's Leave was applied: the cursor on this screen is the
    /// local user's again. The grant release above has already reset the
    /// arming state (closing the gate); re-open it so a push at the edge
    /// where the stint ended can arm a takeover without a detour into the
    /// interior first.
    pub(crate) fn note_controller_left(&self) {
        self.shared.reverse_zone_dirty.store(true, Ordering::SeqCst);
        self.trace_input("zone_gate", "open: controller left");
        self.shared
            .reverse_local_owner
            .store(true, Ordering::SeqCst);
        self.trace_input("reverse_owner", "local: controller left");
    }

    /// v0.2.34: a Target parks its cursor at screen center when the
    /// controller leaves, instead of leaving it on the shared edge. Mac only:
    /// the Mac had no hidden-cursor handoff, so it left a visible leftover
    /// pointer, and that pinned clamp-band spot let one stray zero-delta
    /// touch complete the local-owner short dwell and steal the controller
    /// role (production 2026-11-13 16:01:51.14). Windows stays off: its
    /// cursor is the user's primary pointer.
    pub(super) const TARGET_PARK_ON_LEAVE: bool = cfg!(target_os = "macos");

    /// Warp the cursor to the center of `screen`, drop every pinned-edge
    /// reverse anchor, and (when the local hook is live to reveal it on the
    /// next physical motion) hide the cursor until the local user moves.
    /// Returns the park point, or `None` when disabled.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn park_target_cursor_after_leave(
        &self,
        enabled: bool,
        screen: (i32, i32),
    ) -> Option<(i32, i32)> {
        self.park_target_cursor_after_leave_bounds(enabled, (0, 0, screen.0, screen.1))
    }

    pub(crate) fn park_target_cursor_after_leave_bounds(
        &self,
        enabled: bool,
        bounds: (i32, i32, i32, i32),
    ) -> Option<(i32, i32)> {
        let (vx, vy, vw, vh) = bounds;
        if !enabled || vw <= 0 || vh <= 0 {
            return None;
        }
        let (cx, cy) = (vx + vw / 2, vy + vh / 2);
        *self
            .shared
            .reverse_pinned_touch
            .lock()
            .expect("reverse_pinned") = None;
        *self.shared.reverse_last_pos.lock().expect("reverse_pos") = None;
        *self.shared.reverse_arm_since.lock().expect("reverse_arm") = None;
        *self.shared.reverse_last_tick.lock().expect("reverse_tick") = None;
        self.trace_input("target_park", format!("({cx},{cy}) controller left"));
        crate::platform::warp_mouse_position(cx, cy);
        let hook_live = self
            .shared
            .input_hook_control
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        if hook_live {
            self.trace_input("cursor_idle_hide", "until local motion");
            crate::platform::hide_cursor_until_local_motion();
        }
        Some((cx, cy))
    }

    /// On platforms without center-park-on-leave (Windows), unpin the target
    /// cursor 16px inward from the shared edge when the controller leaves so
    /// an optical sensor's zero-delta tick at `x=0` / `x=w-1` cannot open
    /// `reverse_pinned_touch` and steal control back without user movement.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn inset_target_cursor_after_leave(&self, screen: (i32, i32)) -> Option<(i32, i32)> {
        self.inset_target_cursor_after_leave_bounds((0, 0, screen.0, screen.1))
    }

    pub(crate) fn inset_target_cursor_after_leave_bounds(
        &self,
        bounds: (i32, i32, i32, i32),
    ) -> Option<(i32, i32)> {
        const INSET_PX: i32 = 16;
        let (vx, vy, vw, vh) = bounds;
        if vw <= INSET_PX * 2 || vh <= INSET_PX * 2 {
            return None;
        }
        *self
            .shared
            .reverse_pinned_touch
            .lock()
            .expect("reverse_pinned") = None;
        *self.shared.reverse_arm_since.lock().expect("reverse_arm") = None;
        *self.shared.reverse_last_tick.lock().expect("reverse_tick") = None;

        let edge = self.shared.input_engine.lock().expect("engine").edge();
        let (sx, sy) = self.shared.input_sink.lock().expect("sink").cursor;
        let (px, py) = (
            Self::screen_units_to_px(sx, vw.max(1) as u32),
            Self::screen_units_to_px(sy, vh.max(1) as u32),
        );
        let (nx, ny) = match edge {
            tetherly_core::ScreenEdge::Left if px < INSET_PX => (INSET_PX, py),
            tetherly_core::ScreenEdge::Right if px >= vw - INSET_PX => (vw - 1 - INSET_PX, py),
            tetherly_core::ScreenEdge::Top if py < INSET_PX => (px, INSET_PX),
            tetherly_core::ScreenEdge::Bottom if py >= vh - INSET_PX => (px, vh - 1 - INSET_PX),
            _ => return None,
        };
        let (usx, usy) = (
            Self::px_to_screen_units(nx, vw.max(1) as u32),
            Self::px_to_screen_units(ny, vh.max(1) as u32),
        );
        self.shared.input_sink.lock().expect("sink").cursor = (usx, usy);
        let (wx, wy) = (vx + nx, vy + ny);
        self.trace_input(
            "target_inset",
            format!("({},{})->({wx},{wy}) edge={edge}", vx + px, vy + py),
        );
        crate::platform::warp_mouse_position(wx, wy);
        Some((wx, wy))
    }

    /// Refresh physical activity timestamp without accumulating movement distance.
    pub(super) fn note_reverse_physical_activity(&self) {
        *self.shared.reverse_last_move.lock().expect("reverse_move") =
            Some(std::time::Instant::now());
    }

    /// Cooldown that applies to the current Target session.
    pub(super) fn reverse_cooldown_ms(&self) -> u128 {
        if self.shared.reverse_local_owner.load(Ordering::SeqCst) {
            Self::REVERSE_COOLDOWN_LOCAL_OWNER_MS
        } else {
            Self::REVERSE_COOLDOWN_MS
        }
    }

    /// Short dwell (the topology `delay_ms`, floored at
    /// `REVERSE_DWELL_ARMED_MS`).
    pub(super) fn reverse_short_dwell_ms(&self) -> u64 {
        Self::REVERSE_DWELL_ARMED_MS.max(
            self.shared
                .topology_layout
                .lock()
                .expect("topology_layout")
                .config
                .delay_ms as u64,
        )
    }

    pub(super) fn is_reverse_edge_blocked(&self, x: i32, y: i32, width: i32, height: i32) -> bool {
        if self.is_input_outbound_blocked() {
            return true;
        }
        let corner_lock_px = self
            .shared
            .topology_layout
            .lock()
            .expect("topology_layout")
            .config
            .corner_lock_size_px;
        let corner_lock_active = corner_lock_px > 0
            && width > 0
            && height > 0
            && width.min(height) >= (corner_lock_px as i32).saturating_mul(3);
        if corner_lock_active
            && tetherly_core::TopologyValidator::is_in_corner_zone(
                x,
                y,
                width as u32,
                height as u32,
                corner_lock_px,
            )
        {
            return true;
        }
        let crossing_modifier = crate::store::CrossingModifier::from_u8(
            self.shared.input_crossing_modifier.load(Ordering::Acquire),
        );
        crossing_modifier != crate::store::CrossingModifier::None
            && !crate::platform::is_crossing_modifier_held(crossing_modifier)
    }

    /// Deskflow "switch at the shared edge" for the controlled side.
    ///
    /// While this node is the Target, a sustained physical push through its
    /// own configured edge takes over as controller automatically — the
    /// reverse direction (e.g. Windows -> Mac) needs no UI click. Accidental
    /// flips are fenced by three gates:
    ///
    /// 1. a two-tier distance gate: a mouse with 300px of real traversal
    ///    behind it fires after the short dwell (`REVERSE_DWELL_ARMED_MS`);
    ///    a mouse with zero travel — the entry placement parks it ON the
    ///    shared edge — must instead hold the long contiguous dwell
    ///    (`REVERSE_DWELL_UNARMED_MS`); the engine already mirrors the
    ///    declared edge (`set_edge` on accept and policy change), so it is
    ///    read lock-only here — no policy clone on the per-move hot path;
    /// 2. gap-continuity dwell: boundary-touching events must keep arriving
    ///    (gap <= 150ms) for the tier's dwell length. A
    ///    sustained push emits a dense event stream and fires; two isolated
    ///    bumps any timespan apart never do, because the second bump's gap
    ///    since the previous touch event resets the dwell. (A plain
    ///    elapsed-since-first-touch check would flip on "bump + bump 500ms
    ///    later", and a "recent input within 2s" gate is tautological — the
    ///    triggering event itself is recent input.)
    /// 3. a 3s cooldown between automatic flips prevents storm flip-flops.
    ///
    /// The flip itself reuses the polite-takeover attach path, so the
    /// global single-outbound-channel invariant still holds.
    pub(super) fn maybe_auto_reverse(
        &self,
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        width: i32,
        height: i32,
    ) {
        if self.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Target) {
            return;
        }
        if self.is_input_outbound_blocked() {
            return;
        }
        // Distance gate input: the accumulator was just updated by the caller
        // (idle-reset + coordinate deltas; see drive_input_delta).
        let distance_armed =
            self.shared.reverse_move_accum_px.load(Ordering::SeqCst) >= Self::REVERSE_ARM_MIN_PX;
        let edge = {
            let server = self.shared.input_engine.lock().expect("engine");
            server.edge()
        };
        // v0.2.41 local-hand ownership (Deskflow: the physical mouse owns
        // the cursor it moves). The fences below protect a controller
        // cursor PARKED on the entry edge; once a local hand has moved it
        // into the interior (zone gate open) and travelled a real distance,
        // nothing is parked any more — the hand's push is the same gesture
        // as a controller-side crossing (production 23:08:15: a 180 px
        // sweep waited ~7 s behind the 600 ms dwell and 3 s cooldown).
        let accum_px = self.shared.reverse_move_accum_px.load(Ordering::SeqCst);
        if !self.shared.reverse_local_owner.load(Ordering::SeqCst)
            && self.shared.reverse_zone_dirty.load(Ordering::SeqCst)
            && accum_px >= Self::REVERSE_HAND_OWNS_PX
        {
            self.shared
                .reverse_local_owner
                .store(true, Ordering::SeqCst);
            tracing::info!(
                accum_px,
                "auto-reverse: local hand moved the cursor; owns it"
            );
            self.trace_input(
                "reverse_owner",
                format!("local: hand moved accum={accum_px}"),
            );
        }
        let local_owner = self.shared.reverse_local_owner.load(Ordering::SeqCst);
        let now = std::time::Instant::now();
        {
            let last_flip = self.shared.last_auto_reverse.lock().expect("last_flip");
            if let Some(t) = *last_flip {
                if now.duration_since(t).as_millis() < self.reverse_cooldown_ms() {
                    return;
                }
            }
        }

        // Same boundary normalization the controller path uses: the OS
        // clamps the cursor to [0, size-1], so a boundary touch is promoted
        // to the true edge when the push direction agrees.
        let (target_x, target_y) = match edge {
            tetherly_core::ScreenEdge::Right
                if x >= width.saturating_sub(2) || (x >= width.saturating_sub(8) && dx > 0) =>
            {
                (width, y)
            }
            tetherly_core::ScreenEdge::Bottom
                if y >= height.saturating_sub(2) || (y >= height.saturating_sub(8) && dy > 0) =>
            {
                (x, height)
            }
            tetherly_core::ScreenEdge::Top if y <= 2 || (y <= 8 && dy < 0) => (x, 0),
            tetherly_core::ScreenEdge::Left if x <= 2 || (x <= 8 && dx < 0) => (0, y),
            _ => {
                // Cursor away from the edge zone: the push is over.
                // v0.2.27 zone gate: this event also PROVES the cursor has
                // been outside the reverse-trigger zone during this Target
                // session — the user has entered the screen, so a later
                // deliberate push back to the shared edge may arm the dwell.
                self.shared.reverse_zone_dirty.store(true, Ordering::SeqCst);
                *self.shared.reverse_arm_since.lock().expect("reverse_arm") = None;
                *self.shared.reverse_last_tick.lock().expect("reverse_tick") = None;
                return;
            }
        };
        let crossed = match edge {
            tetherly_core::ScreenEdge::Right => target_x >= width,
            tetherly_core::ScreenEdge::Bottom => target_y >= height,
            tetherly_core::ScreenEdge::Top => target_y <= 0,
            tetherly_core::ScreenEdge::Left => target_x <= 0,
        };
        if self.is_reverse_edge_blocked(x, y, width, height) {
            *self.shared.reverse_arm_since.lock().expect("reverse_arm") = None;
            *self.shared.reverse_last_tick.lock().expect("reverse_tick") = None;
            *self
                .shared
                .reverse_pinned_touch
                .lock()
                .expect("reverse_pinned") = None;
            return;
        }

        // v0.2.33 local-owner fast path (controller parity): no controller
        // cursor is parked on this screen, so none of the parked-entry
        // fences below has anything to protect. A fast into-edge push
        // (>= the topology `fast_push_delta_px`, the same threshold the
        // controller-side band gate uses) hands over at once; slower or
        // pinned pushes fall through to the short dwell below.
        if local_owner && crossed {
            let into = match edge {
                tetherly_core::ScreenEdge::Right => dx,
                tetherly_core::ScreenEdge::Left => -dx,
                tetherly_core::ScreenEdge::Bottom => dy,
                tetherly_core::ScreenEdge::Top => -dy,
            };
            let fast_push = self
                .shared
                .topology_layout
                .lock()
                .expect("topology_layout")
                .config
                .fast_push_delta_px
                .max(1) as i32;
            if into >= fast_push {
                *self.shared.reverse_arm_since.lock().expect("reverse_arm") = None;
                *self.shared.reverse_last_tick.lock().expect("reverse_tick") = None;
                *self
                    .shared
                    .reverse_pinned_touch
                    .lock()
                    .expect("reverse_pinned") = None;
                tracing::info!(into, fast_push, %edge, "auto-reverse: local-owner fast push");
                self.trace_input("reverse_fast", format!("push into={into} edge={edge}"));
                self.fire_reverse_takeover(edge, x, y, width, height);
                return;
            }
        }

        // v0.2.27 zone gate: the entry placement parks the incoming cursor
        // ON the shared edge — inside the reverse-trigger zone — so from the
        // parked position a single micro jitter toward the edge would arm
        // the dwell and the pinned heartbeat (v0.2.25) would carry it to
        // completion, bouncing the session back within seconds of entry
        // (production 18:16: entry parked at py=0, accum_px=0, control
        // snapped back to Windows 7s after the push had landed). A session
        // whose cursor never left the trigger zone has no "into the screen"
        // yet, hence no "push back" — gate the dwell until an event proves
        // interior presence. Applies regardless of the distance tier: a
        // slide ALONG the shared edge accumulates arming distance without
        // ever leaving the zone.
        if !self.shared.reverse_zone_dirty.load(Ordering::SeqCst) {
            static LAST_ZONE_GATE_LOG: std::sync::Mutex<Option<std::time::Instant>> =
                std::sync::Mutex::new(None);
            let mut last = LAST_ZONE_GATE_LOG.lock().expect("zonelog");
            if last
                .map(|t| t.elapsed() >= std::time::Duration::from_millis(1000))
                .unwrap_or(true)
            {
                *last = Some(std::time::Instant::now());
                tracing::info!(
                    %edge,
                    "auto-reverse: cursor never entered the screen interior; dwell gated"
                );
            }
            return;
        }

        // Distance gate, two-tier (production 2026-11-12, v0.2.23): an
        // ARMED mouse (300px of real traversal) keeps the short delay_ms
        // dwell. An UN-armed mouse no longer gets a hard veto — the entry
        // placement parks the cursor ON the shared edge, so the natural
        // "push from where it sits" gesture accumulates ~0px and was
        // structurally dead — it instead needs the long contiguous dwell
        // below. The blocked log stays, once per second, for attribution.
        if !distance_armed && !local_owner {
            static LAST_BLOCK_LOG: std::sync::Mutex<Option<std::time::Instant>> =
                std::sync::Mutex::new(None);
            let mut last = LAST_BLOCK_LOG.lock().expect("blocklog");
            if last
                .map(|t| t.elapsed() >= std::time::Duration::from_millis(1000))
                .unwrap_or(true)
            {
                *last = Some(std::time::Instant::now());
                tracing::info!(
                    accum_px = self.shared.reverse_move_accum_px.load(Ordering::SeqCst),
                    gate_px = Self::REVERSE_ARM_MIN_PX,
                    %edge,
                    "auto-reverse: distance gate not armed; requiring long dwell"
                );
            }
        }

        // Gap-continuity dwell: touch events must keep arriving within
        // TOUCH_GAP_MS of each other for `delay_ms` before the push counts
        // as sustained. Real mice report at 8-16ms intervals, so 150ms
        // means the pushing hand actually paused; two isolated accidental
        // bumps (typically >=300ms apart) reset the dwell instead. Leaving
        // the edge for longer than TOUCH_GAP_MS disarms the dwell. The
        // constant now lives in `reverse_dwell_advance` (shared with the
        // pinned-dwell heartbeat).
        let now = std::time::Instant::now();
        // Direction discipline (v0.1.97): the event must push INTO the edge
        // to sustain the dwell. The entry placement parks the cursor ON the
        // shared edge; horizontal drift along that edge (dy==0 for a
        // top/bottom edge) used to keep the dwell alive and the target
        // snatched control back seconds after every takeover. Only deltas
        // with an into-the-edge component count as "still pushing".
        //
        // Zero-delta leniency (win→mac reverse takeover fix): the Windows
        // hook may still report dx=dy=0 at the boundary — the OS clamps the
        // cursor to height-1 so consecutive hook positions stop changing
        // even while the hand keeps pushing (the delta-deriving fix removed
        // most of these, but clamped tails remain). A boundary-touching
        // event that arrived CONTIGUOUSLY during an active dwell continues
        // it; only when no dwell is armed does a zero delta need positive
        // direction proof. Without this, `pushing_in` was always false on
        // Windows and the takeover could never fire (silent, no log).
        let dwell_active = self
            .shared
            .reverse_arm_since
            .lock()
            .expect("reverse_arm")
            .is_some();
        // Pinned-open leniency (v0.2.24): the entry placement parks the
        // cursor ON the shared edge, and the OS clamps it there — pushing
        // straight into the edge from the parked spot produces a dy==0
        // event stream (positions never change; the hook's derived delta is
        // zero), so requiring dy>0 to OPEN the dwell made the natural
        // gesture dead (production: the only reverse log lines were
        // "distance gate not armed"). An un-armed mouse at the exact clamp
        // boundary may open the dwell on a zero-delta touch; the long
        // un-armed dwell is the misfire fence. The armed tier keeps the
        // v0.1.97 discipline: dy>0 opens, dy==0 only sustains.
        let pinned_at_clamp = match edge {
            tetherly_core::ScreenEdge::Right => x >= width.saturating_sub(2),
            tetherly_core::ScreenEdge::Bottom => y >= height.saturating_sub(2),
            tetherly_core::ScreenEdge::Top => y <= 2,
            tetherly_core::ScreenEdge::Left => x <= 2,
        };
        // A local-owner push may open from the clamp row too (v0.2.33): the
        // cursor typically already rests on the edge, so the OS reports
        // zero deltas while the hand pushes.
        let pinned_open = pinned_at_clamp && (!distance_armed || local_owner);
        let pushing_in = match edge {
            tetherly_core::ScreenEdge::Right => {
                dx > 0 || (dx == 0 && dwell_active) || (dx == 0 && pinned_open)
            }
            tetherly_core::ScreenEdge::Bottom => {
                dy > 0 || (dy == 0 && dwell_active) || (dy == 0 && pinned_open)
            }
            tetherly_core::ScreenEdge::Top => {
                dy < 0 || (dy == 0 && dwell_active) || (dy == 0 && pinned_open)
            }
            tetherly_core::ScreenEdge::Left => {
                dx < 0 || (dx == 0 && dwell_active) || (dx == 0 && pinned_open)
            }
        };
        let fired = if !crossed || !pushing_in {
            // Left the edge (or slid along it without pushing in): the push
            // is over, reset the dwell — and the pinned-heartbeat anchor with
            // it, or the heartbeat would keep feeding a dead push.
            *self.shared.reverse_arm_since.lock().expect("reverse_arm") = None;
            *self.shared.reverse_last_tick.lock().expect("reverse_tick") = None;
            *self
                .shared
                .reverse_pinned_touch
                .lock()
                .expect("reverse_pinned") = None;
            false
        } else {
            let delay_ms = if distance_armed || local_owner {
                self.reverse_short_dwell_ms()
            } else {
                Self::REVERSE_DWELL_UNARMED_MS
            };
            self.reverse_dwell_advance(now, delay_ms, pinned_at_clamp, (x, y), (width, height))
        };
        if !fired {
            return;
        }
        if local_owner {
            self.trace_input("reverse_fast", format!("short dwell edge={edge}"));
        }
        self.fire_reverse_takeover(edge, x, y, width, height);
    }

    /// Advance the gap-continuity dwell state machine by one tick. Shared by
    /// the physical-event path (`maybe_auto_reverse`) and the pinned-dwell
    /// heartbeat (`spawn_reverse_pinned_heartbeat`) so both feed exactly the
    /// same arm/continuity rules. Returns true when the dwell completed and
    /// the takeover should fire. TOUCH_GAP_MS lives on the caller side (used
    /// in log wording there); the heartbeat passes the same constant.
    pub(super) fn reverse_dwell_advance(
        &self,
        now: std::time::Instant,
        delay_ms: u64,
        record_anchor: bool,
        pos: (i32, i32),
        size: (i32, i32),
    ) -> bool {
        let (x, y) = pos;
        let (width, height) = size;
        const TOUCH_GAP_MS: u64 = 150;
        // v0.2.27 zone gate (also covers the pinned heartbeat, which feeds
        // this same state machine): a Target session whose cursor never
        // left the reverse-trigger zone cannot arm or sustain a dwell —
        // the parked entry position must not be able to bounce itself
        // back via heartbeat-completed jitter dwells.
        if !self.shared.reverse_zone_dirty.load(Ordering::SeqCst) {
            return false;
        }
        let mut arm = self.shared.reverse_arm_since.lock().expect("reverse_arm");
        let mut last_tick = self.shared.reverse_last_tick.lock().expect("reverse_tick");
        match (*arm, *last_tick) {
            (Some(started), Some(prev_tick)) => {
                let sustained = now.duration_since(started).as_millis() as u64 >= delay_ms;
                let contiguous = now.duration_since(prev_tick).as_millis() as u64 <= TOUCH_GAP_MS;
                if sustained && contiguous {
                    *arm = None;
                    *last_tick = None;
                    *self
                        .shared
                        .reverse_pinned_touch
                        .lock()
                        .expect("reverse_pinned") = None;
                    true
                } else if contiguous {
                    // Still pushing: keep accumulating towards delay_ms.
                    // Refresh the continuity anchor — otherwise the gap
                    // check keeps measuring from the very first touch and
                    // any dwell longer than TOUCH_GAP_MS resets forever.
                    *last_tick = Some(now);
                    // v0.2.36: a real sweep opens the dwell one row SHORT
                    // of the clamp (y in the promotion band, dy>0) and only
                    // the NEXT event lands on the clamp row — after which
                    // the OS goes silent. Recording the anchor only on the
                    // first touch left that dwell with no heartbeat to
                    // carry it (production 2026-11-13 17:52–17:56: the Mac
                    // cursor parked here, the Windows hand pushed into the
                    // edge repeatedly, zero reverse log lines). Adopt the
                    // anchor on the first clamped tick of an active dwell.
                    if record_anchor {
                        let mut pinned = self
                            .shared
                            .reverse_pinned_touch
                            .lock()
                            .expect("reverse_pinned");
                        if pinned.is_none() {
                            *pinned = Some((now, x, y, width, height));
                            drop(pinned);
                            self.shared.reverse_dwell_wake.notify_one();
                        }
                    }
                    false
                } else {
                    // Gap too long: a fresh push, not a continuation.
                    *arm = Some(now);
                    *last_tick = Some(now);
                    if record_anchor {
                        *self
                            .shared
                            .reverse_pinned_touch
                            .lock()
                            .expect("reverse_pinned") = Some((now, x, y, width, height));
                        self.shared.reverse_dwell_wake.notify_one();
                    }
                    false
                }
            }
            _ => {
                // First touch of a new push. When the cursor sits in the
                // clamp band, record the heartbeat anchor: the OS will
                // stop reporting moves while the hand keeps pushing
                // (Windows LL hooks fire only on cursor movement), and
                // the heartbeat task must then carry the dwell.
                if record_anchor {
                    *self
                        .shared
                        .reverse_pinned_touch
                        .lock()
                        .expect("reverse_pinned") = Some((now, x, y, width, height));
                    self.shared.reverse_dwell_wake.notify_one();
                }
                *arm = Some(now);
                *last_tick = Some(now);
                false
            }
        }
    }

    /// Pinned-dwell heartbeat (v0.2.25): Windows LL mouse hooks fire only
    /// when the cursor MOVES. The entry placement parks the cursor ON the
    /// shared edge and the OS clamps it there, so a continued physical push
    /// into the edge produces NO further WM_MOUSEMOVE after the first
    /// boundary touch — the gap-continuity dwell starves on its first tick
    /// and no dwell target beyond that single touch is reachable (production
    /// 2026-11-12 09:34: each push logged exactly one "requiring long dwell"
    /// line; the 600ms gate never had a chance to accumulate). This task
    /// carries the dwell from the heartbeat anchor: while the anchor is
    /// fresh (TOUCH_GAP_MS since the last heartbeat tick — i.e. "the hand
    /// never demonstrably left"), it re-runs the same dwell state machine
    /// every HEARTBEAT_PERIOD_MS. Any physical event that moves the cursor
    /// off the clamp band re-enters maybe_auto_reverse with
    /// !crossed/!pushing_in and clears the anchor; the heartbeat also stops
    /// once the dwell fires or the anchor ages out (PUSH_ABANDON_MS).
    pub fn spawn_reverse_pinned_heartbeat(&self) {
        const HEARTBEAT_PERIOD_MS: u64 = 30;
        const PUSH_ABANDON_MS: u64 = 3000;
        let node = self.clone_handle();
        tokio::spawn(async move {
            let mut stop = node.shared.shutdown.subscribe();
            loop {
                if node
                    .shared
                    .reverse_pinned_touch
                    .lock()
                    .expect("reverse_pinned")
                    .is_none()
                {
                    let notified = node.shared.reverse_dwell_wake.notified();
                    tokio::pin!(notified);
                    if node
                        .shared
                        .reverse_pinned_touch
                        .lock()
                        .expect("reverse_pinned")
                        .is_none()
                    {
                        tokio::select! {
                            _ = stop.changed() => {
                                if *stop.borrow() {
                                    break;
                                }
                                continue;
                            }
                            _ = &mut notified => {}
                        }
                    }
                }
                tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(HEARTBEAT_PERIOD_MS)) => {}
                }
                if *stop.borrow() {
                    break;
                }
                let now = std::time::Instant::now();
                // Feed only while an anchor exists and is fresh enough to
                // still plausibly represent "the hand is holding the push".
                // A hand-held push leaves the cursor pinned, so the anchor
                // position must also match where the cursor was last seen.
                let anchor = *node
                    .shared
                    .reverse_pinned_touch
                    .lock()
                    .expect("reverse_pinned");
                let Some((touched_at, ax, ay, aw, ah)) = anchor else {
                    continue;
                };
                if now.duration_since(touched_at).as_millis() as u64 > PUSH_ABANDON_MS {
                    // Stale anchor: the push was abandoned (hand lifted; any
                    // new push would re-record a fresh anchor). Clear it.
                    *node
                        .shared
                        .reverse_pinned_touch
                        .lock()
                        .expect("reverse_pinned") = None;
                    continue;
                }
                // Same role gate as maybe_auto_reverse: the heartbeat only
                // exists to complete a Target-side reverse takeover.
                if node.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Target) {
                    continue;
                }
                if node.is_reverse_edge_blocked(ax, ay, aw, ah) {
                    *node.shared.reverse_arm_since.lock().expect("reverse_arm") = None;
                    *node.shared.reverse_last_tick.lock().expect("reverse_tick") = None;
                    *node
                        .shared
                        .reverse_pinned_touch
                        .lock()
                        .expect("reverse_pinned") = None;
                    continue;
                }
                // Cooldown gate mirrors the physical path.
                {
                    let cooldown = node.reverse_cooldown_ms();
                    let last_flip = node.shared.last_auto_reverse.lock().expect("last_flip");
                    if let Some(t) = *last_flip {
                        if now.duration_since(t).as_millis() < cooldown {
                            continue;
                        }
                    }
                }
                let distance_armed = node.shared.reverse_move_accum_px.load(Ordering::SeqCst)
                    >= Node::REVERSE_ARM_MIN_PX;
                let local_owner = node.shared.reverse_local_owner.load(Ordering::SeqCst);
                let delay_ms = if distance_armed || local_owner {
                    node.reverse_short_dwell_ms()
                } else {
                    Node::REVERSE_DWELL_UNARMED_MS
                };
                // Anchor is NOT re-recorded from the heartbeat (record_anchor
                // = false): the physical first-touch event owns the anchor;
                // the heartbeat only advances the clock.
                if node.reverse_dwell_advance(now, delay_ms, false, (ax, ay), (aw, ah)) {
                    let edge = {
                        let server = node.shared.input_engine.lock().expect("engine");
                        server.edge()
                    };
                    info!(
                        "auto-reverse: pinned heartbeat completed the dwell; requesting takeover"
                    );
                    node.trace_input(
                        "reverse_heartbeat",
                        format!("pinned dwell done at ({ax},{ay}) local_owner={local_owner}"),
                    );
                    node.fire_reverse_takeover(edge, ax, ay, aw, ah);
                }
            }
        });
    }

    /// The takeover half of maybe_auto_reverse (post-dwell): cooldown stamp,
    /// peer resolution, proportional entry mapping, and the polite-attach
    /// spawn. Split out so the pinned heartbeat can fire the identical path.
    pub(super) fn fire_reverse_takeover(
        &self,
        edge: tetherly_core::ScreenEdge,
        x: i32,
        y: i32,
        _width: i32,
        _height: i32,
    ) {
        let now = std::time::Instant::now();
        *self.shared.last_auto_reverse.lock().expect("last_flip") = Some(now);

        let Some((session_peer, orig_session_id)) = self
            .shared
            .active_input_tunnel
            .lock()
            .expect("active_input_tunnel")
            .as_ref()
            .map(|s| (s.peer_id.clone(), s.session_id.clone()))
        else {
            return;
        };
        let display_edge: tetherly_core::DisplayEdge = edge.into();
        let adj_peer = self
            .shared
            .topology_layout
            .lock()
            .expect("topology_layout")
            .neighbors
            .get(&display_edge)
            .map(|n| n.peer_id.clone());
        let peer = adj_peer.unwrap_or_else(|| session_peer.clone());
        info!(peer = %peer, session_peer = %session_peer, %edge, "auto-reverse: sustained edge push; requesting polite takeover");
        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "input_tunnel_auto_reverse",
            Some(peer.clone()),
            format!("Edge-push takeover requested toward peer {peer} (edge {edge})"),
            true,
        );

        let node = self.clone_handle();
        let release_orig_controller = if session_peer != peer {
            DeviceId::parse(&session_peer).ok()
        } else {
            None
        };
        // Deskflow proportional entry: map the edge-push position onto the
        // controller-side screen being taken over, so its cursor starts
        // where the push happened instead of at a stale resting spot.
        // Same mapping the forward auto_link crossing uses.
        let push_pos = (x, y);
        let mapped_peer = peer.clone();
        fn mapped_entry(
            node: &Node,
            mapped_peer: &str,
            display_edge: tetherly_core::DisplayEdge,
            push_pos: (i32, i32),
        ) -> Option<(i32, i32)> {
            let layout = node.shared.topology_layout.lock().expect("topology_layout");
            let neighbor = layout
                .neighbors
                .iter()
                .find(|(_, n)| n.peer_id == mapped_peer)
                .map(|(_, n)| n.clone());
            let local_display = layout.display;
            let remote = node
                .shared
                .peer_topologies
                .lock()
                .expect("peer_topologies")
                .get(mapped_peer)
                .map(|p| p.display);
            neighbor.zip(remote).map(|(n, remote_display)| {
                map_edge_exit_to_entry(
                    &local_display,
                    display_edge,
                    push_pos,
                    &remote_display,
                    n.peer_edge,
                    n.offset,
                )
            })
        }
        let entry = mapped_entry(self, &mapped_peer, display_edge, push_pos);
        let (entry_x, entry_y) = entry
            .map(|(ex, ey)| (Some(ex), Some(ey)))
            .unwrap_or((None, None));
        let rt = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.shared.rt_handle.lock().expect("rt_handle").clone());
        if let Some(handle) = rt {
            let now_ms = self.shared.clock.unix_ms();
            handle.spawn(async move {
                if let Some(orig) = release_orig_controller {
                    let rel = InputTunnelReleaseFrame {
                        session_id: orig_session_id,
                        exit_edge: Some(display_edge),
                        return_x: None,
                        return_y: None,
                        reason: "reverse takeover by target".to_string(),
                        timestamp_ms: now_ms,
                    };
                    if let Ok(inner) = rel.to_frame() {
                        let _ = node.send_to(&orig, inner).await;
                    }
                }
                if let Err(e) = node
                    .input_tunnel_attach(&peer, Some(display_edge), entry_x, entry_y)
                    .await
                {
                    warn!(peer = %peer, %e, "auto-reverse takeover attach failed");
                }
            });
        } else {
            warn!("auto-reverse: no runtime handle available; cannot take over");
        }
    }
}
