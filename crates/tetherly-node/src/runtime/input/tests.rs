// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input runtime test suites.

#[allow(unused_imports)]
pub(super) use super::super::*;
#[allow(unused_imports)]
pub(super) use super::*;

#[cfg(test)]
#[allow(clippy::module_inception)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tetherly_core::InputKind;

    /// Secure Event Input banner: once per holder per window — a new
    /// holder or an expired window warns again, back-and-forth crossings
    /// under the same holder do not.
    #[test]
    fn secure_input_warns_once_per_holder_per_window() {
        assert!(should_warn_secure_input(None, 720, 1_000));
        assert!(!should_warn_secure_input(
            Some((720, 1_000)),
            720,
            1_000 + 59_999
        ));
        assert!(should_warn_secure_input(
            Some((720, 1_000)),
            720,
            1_000 + SECURE_INPUT_REWARN_MS
        ));
        assert!(should_warn_secure_input(Some((720, 1_000)), 9, 2_000));
        // A clock step backwards never re-fires inside the window.
        assert!(!should_warn_secure_input(Some((720, 5_000)), 720, 1_000));
        assert!(secure_input_banner_body("ChatGPT").contains("「ChatGPT」"));
        assert!(secure_input_banner_body("").starts_with("某个应用"));
    }

    /// §175 (remediation plan §5 Needs-confirmation): `ensure_input_capture`
    /// used a plain check-then-act on `input_capture_active`. Between the
    /// check and the flag set (which only happens AFTER `start_input_hooks`
    /// returns — the tap thread blocks on tap readiness), a second
    /// concurrent caller (1s link-watcher tick racing a tunnel accept)
    /// passed the same gate and spawned hooks again. On macOS the second
    /// tap had no guard at all: an orphan CGEventTap fed a stale
    /// `keyboard_armed` Arc. The gate is now an atomic claim; the test
    /// proves exactly one claimant wins under contention and the slot
    /// frees on release.
    #[test]
    fn capture_spawn_claim_admits_exactly_one_contenting_caller() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("ensure-race");
        const CALLERS: usize = 8;
        let winners = std::sync::Arc::new(AtomicUsize::new(0));
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            for _ in 0..CALLERS {
                let node = &node;
                let winners = std::sync::Arc::clone(&winners);
                handles.push(s.spawn(move || {
                    if node.try_claim_capture_spawn() {
                        winners.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
        });
        assert_eq!(
            winners.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "exactly one caller may hold the spawn claim under contention"
        );
        // A failed spawn attempt releases the slot so a later retry (link
        // watcher's next tick) can claim it again.
        node.release_capture_spawn_claim();
        assert!(
            node.try_claim_capture_spawn(),
            "released slot must be re-claimable"
        );
        node.release_capture_spawn_claim();
        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §120 P2: a full send queue used to deliver a batch's head and then
    /// error out — e.g. a key-down sent with its key-up lost (stuck key). A
    /// batch is now all-or-nothing for its non-Move events; Moves are the
    /// only frames shed under pressure.
    #[tokio::test]
    async fn input_batch_is_atomic_under_queue_pressure() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("input-atomic");
        let (tx, mut rx) = mpsc::channel::<InnerFrame>(2);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        let batch = vec![
            InputEvent::key(1, 30, true, 0),
            InputEvent::key(2, 31, true, 0),
            InputEvent::key(3, 30, false, 0),
        ];
        assert!(node.send_input_events(batch, "test").is_err());
        assert!(rx.try_recv().is_err(), "partial batch delivered");

        // Moves are shed so the essential events still fit, in order.
        let batch = vec![
            InputEvent::move_to(4, 1, 1),
            InputEvent::key(5, 30, true, 0),
            InputEvent::move_to(6, 2, 2),
            InputEvent::key(7, 30, false, 0),
        ];
        node.send_input_events(batch, "test").unwrap();
        let a = rx.try_recv().unwrap();
        let b = rx.try_recv().unwrap();
        assert_eq!(a.ty, tetherly_core::input::TYPE_INPUT_KEY);
        assert_eq!(b.ty, tetherly_core::input::TYPE_INPUT_KEY);
        assert!(a.payload != b.payload, "down then up, in order");
        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v0.2.30 input-engine trace ring: bounded at `INPUT_TRACE_CAP`
    /// (oldest dropped), timestamps from the node clock, and the seat
    /// rescue path records itself so a stranded-seat triage no longer
    /// needs the daemon log.
    #[tokio::test]
    async fn input_trace_ring_is_bounded_and_records_rescue() {
        let (node, _dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "input-trace",
                10_000,
            );
        node.shared
            .input_capture_active
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let empty = node.input_trace_report().await;
        assert!(empty.ok);
        assert_eq!(empty.capacity, INPUT_TRACE_CAP);
        assert_eq!(empty.seat, "local");
        assert!(empty.entries.is_empty());

        for i in 0..(INPUT_TRACE_CAP + 6) {
            clock.set(10_000 + i as u64);
            node.trace_input("seat", format!("entry {i}"));
        }
        let snap = node.input_trace_snapshot();
        assert_eq!(snap.len(), INPUT_TRACE_CAP, "ring must drop the oldest");
        assert_eq!(snap[0].detail, "entry 6");
        assert_eq!(snap[0].ts_ms, 10_006);
        assert_eq!(
            snap[INPUT_TRACE_CAP - 1].detail,
            format!("entry {}", INPUT_TRACE_CAP + 5)
        );

        clock.set(20_000);
        node.rescue_seat_to_local(false);
        let snap = node.input_trace_snapshot();
        let last = snap.last().expect("rescue entry");
        assert_eq!(last.kind, "rescue");
        assert_eq!(last.ts_ms, 20_000);
        assert!(
            last.detail.contains("release_grant=false"),
            "rescue detail must name the grant decision, got {:?}",
            last.detail
        );
        assert_eq!(snap.len(), INPUT_TRACE_CAP);
    }

    /// Regression (production 2026-11-12): while the operator typed on the
    /// remote machine, the roaming tunnel's `last_activity_ms` was refreshed
    /// only by mouse moves (the touch lived at the tail of
    /// `drive_input_delta`), so a pure typing stretch looked idle. The 1s
    /// link watcher calls `input_tunnel_status()` every tick, whose inline
    /// sweep reaps the tunnel once `idle_timeout_secs` passes without a
    /// MOUSE event — and the same tick's `reconcile_stranded_remote_seat()`
    /// then finds seat==Remote with no Controller grant and rescues the seat
    /// to Local: the keyboard snaps back to the local machine mid-typing
    /// (86 `input_tunnel_idle_timeout` reaps recorded in one production day
    /// under `idle_timeout_secs=10`; watcher tick phase aligned with every
    /// reap timestamp). Typing — and every other delivered input kind — must
    /// count as tunnel activity.
    #[tokio::test]
    async fn typing_keeps_the_roaming_tunnel_alive_through_the_watcher_idle_sweep() {
        let (node, _dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "typing-idle",
                10_000,
            );
        node.update_input_policy(InputTunnelPolicyUpdate {
            // The sanitizer floors this at 10s (clamp(10, 86400)) — the same
            // aggressive value the production node runs.
            idle_timeout_secs: Some(10),
            ..Default::default()
        })
        .unwrap();
        // Never auto-arm the real input-capture hooks inside a test host
        // (this machine may have accessibility granted).
        node.shared
            .input_capture_active
            .store(true, std::sync::atomic::Ordering::SeqCst);

        // Enter the Remote seat the way the drive path does.
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            let crossed = engine.local_move_delta(1919, 500, 4, 0);
            assert_eq!(crossed, Some(tetherly_core::ScreenEdge::Right));
            engine.drain();
        }
        // Arm the controller grant the way the attach path does.
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_typing".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: clock.unix_ms(),
            last_activity_ms: clock.unix_ms(),
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        // A live outbound channel so the keystrokes are really delivered.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<tetherly_core::InnerFrame>(64);
        *node.shared.input_out.lock().unwrap() = Some((0, tx));

        // Type: down/up keystrokes with the clock advancing between them.
        for ms in [10_200u64, 10_600, 11_000] {
            clock.set(ms);
            node.drive_input_key(0x04, true).unwrap();
            node.drive_input_key(0x04, false).unwrap();
        }
        // The keystrokes really crossed the outbound channel.
        assert!(rx.try_recv().is_ok(), "keystrokes must be delivered");

        // The last keystroke refreshed the slot to the clock's now.
        let last = node
            .shared
            .active_input_tunnel
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .last_activity_ms;
        assert_eq!(last, 11_000, "typing must refresh the tunnel's idle clock");

        // Advance 9.5s past the last keystroke (inside the 10s window, but
        // 10.5s past the arm time) and run the watcher's exact tick:
        // `input_tunnel_status()` (sweep) then the stranded-seat reconcile.
        // Without the typing refresh the sweep reaps here and the reconcile
        // rescues the seat — the production interruption, deterministically.
        clock.set(20_500);
        let status = node.input_tunnel_status();
        assert!(
            status.session.is_some(),
            "a tunnel kept alive by typing must survive the idle sweep"
        );
        assert!(
            !node.reconcile_stranded_remote_seat(),
            "an actively-typed roaming stint must not be rescued"
        );
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);
    }

    /// The roaming TARGET has no heartbeat keepalive (heartbeats are
    /// ADR-138-session-only), so inbound input frames are its only activity
    /// signal. Without the pump touch its slot goes stale during active
    /// control and the target's own watcher sweep reaps it mid-use — the
    /// reconcile no longer sees the receiving role and the controlled side
    /// self-rescues while the operator is typing.
    #[tokio::test]
    async fn inbound_frames_keep_the_target_tunnel_alive_through_the_idle_sweep() {
        let (node, _dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "target-idle",
                10_000,
            );
        node.update_input_policy(InputTunnelPolicyUpdate {
            // The sanitizer floors this at 10s (clamp(10, 86400)).
            idle_timeout_secs: Some(10),
            ..Default::default()
        })
        .unwrap();
        node.shared
            .input_capture_active
            .store(true, std::sync::atomic::Ordering::SeqCst);

        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_target".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Target,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 10_000,
            last_activity_ms: 10_000,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        // Frames flowing (the controller is actively typing) must refresh
        // the slot even though this side sends nothing.
        clock.set(11_600);
        node.note_inbound_tunnel_activity("tdev_peer");
        clock.set(18_000);
        let status = node.input_tunnel_status();
        assert!(
            status.session.is_some(),
            "an actively driven target tunnel must survive the idle sweep"
        );

        // Control: with NO inbound activity the same window reaps the slot
        // (the governance semantics are unchanged — idle still releases).
        clock.set(25_000);
        let status = node.input_tunnel_status();
        assert!(
            status.session.is_none(),
            "a silent tunnel is reaped by design"
        );
    }

    /// Regression (production 2026-11-13, v0.2.27): the idle sweep reaped a
    /// ROAMING stint whose operator simply paused — the 1s watcher then
    /// re-armed a fresh session every ~11s and each re-arm's same-peer
    /// takeover request demoted the live stint on the target (keyboard dead
    /// mid-control; audit showed a perpetual started→idle_timeout→started
    /// loop). A Remote engine seat IS active use: the sweep must skip it and
    /// let the roaming machinery end the stint instead.
    #[tokio::test]
    async fn roaming_stint_survives_the_idle_sweep_while_seat_is_remote() {
        let (node, _dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "roaming-idle",
                10_000,
            );
        node.update_input_policy(InputTunnelPolicyUpdate {
            idle_timeout_secs: Some(10),
            ..Default::default()
        })
        .unwrap();
        node.shared
            .input_capture_active
            .store(true, std::sync::atomic::Ordering::SeqCst);

        // Roaming: engine seat Remote, controller grant armed.
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            let crossed = engine.local_move_delta(1919, 500, 4, 0);
            assert_eq!(crossed, Some(tetherly_core::ScreenEdge::Right));
            engine.drain();
        }
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_roaming".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 10_000,
            last_activity_ms: 10_000,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        // 11s of TOTAL silence (no events at all) — the seat is still Remote.
        clock.set(21_000);
        let status = node.input_tunnel_status();
        assert!(
            status.session.is_some(),
            "a roaming stint must survive the idle sweep no matter how idle it is"
        );

        // The stint ends through the roaming machinery (engine return) —
        // afterwards the same stale slot is sweepable again.
        node.shared.input_engine.lock().unwrap().force_local();
        let status = node.input_tunnel_status();
        assert!(
            status.session.is_none(),
            "once the seat is back Local the stale slot is reaped by design"
        );
    }

    /// Regression (production 2026-11-11): the target-side input tunnel
    /// survived the control session's end. With a stale
    /// `active_input_tunnel` of role Target, every local drive event was
    /// routed into the reverse-takeover arming branch — the normal edge
    /// crossing never ran and Windows could not cross into the Mac until
    /// the tunnel was manually released. Every session end (operator stop
    /// here; engine return / inbound Leave / peer gone elsewhere) must
    /// release the grant.
    /// Regression (production 2026-11-11): the drive path crossed into
    /// Remote while this node owned no outbound channel; with no further
    /// local events the seat sat Remote and MOUSE_RELAY kept swallowing the
    /// physical mouse. The watcher reconciliation must force the seat back
    /// to local — and must never rescue a genuinely controlled target.
    #[tokio::test]
    async fn stranded_remote_seat_is_reconciled_without_user_events() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("stranded-seat");

        // Cross into Remote the way the drive path does.
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            let crossed = engine.local_move_delta(1919, 500, 4, 0);
            assert_eq!(crossed, Some(tetherly_core::ScreenEdge::Right));
            engine.drain();
        }
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);
        assert!(
            !node.input_channel_open_sync(),
            "no channel in the stranded case"
        );

        // A genuinely controlled target must be spared.
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_ctl".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Target,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        assert!(
            !node.reconcile_stranded_remote_seat(),
            "a controlled target's remote seat is legitimate"
        );
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);

        // Grant gone (the stale-tunnel scenario): reconcile rescues the seat.
        *node.shared.active_input_tunnel.lock().unwrap() = None;
        assert!(
            node.reconcile_stranded_remote_seat(),
            "stranded remote seat must be rescued"
        );
        assert_eq!(node.input_engine_seat(), CursorSeat::Local);
        assert_eq!(
            *node.shared.input_seat.lock().unwrap(),
            Some(CursorSeat::Local)
        );
        assert!(!node.is_keyboard_armed(), "arming must be released");
        // Idempotent: nothing left to rescue.
        assert!(!node.reconcile_stranded_remote_seat());
    }

    /// Regression (production 2026-11-11 23:47, v0.2.14): both engines sat
    /// Remote, frames flowed over the persistent channel, and NO session
    /// existed on either side — the reconcile guard used "channel open" as
    /// the skip proxy, and the persistent channel survives session releases,
    /// so the rescue never fired and both physical mice froze until an
    /// operator stop. "Channel open" is not authorization: only a live
    /// Controller grant is.
    #[tokio::test]
    async fn ghost_roam_remote_seat_is_reconciled_despite_open_channel() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("ghost-seat");

        // Cross into Remote the way the drive path does.
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            let crossed = engine.local_move_delta(1919, 500, 4, 0);
            assert_eq!(crossed, Some(tetherly_core::ScreenEdge::Right));
            engine.drain();
        }
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);

        // The persistent channel survives a session release: simulate it
        // with a live queue so `input_channel_open_sync()` is true while no
        // grant exists at all — the exact ghost-roam state.
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        tokio::spawn(async move {
            let mut rx = rx;
            while rx.recv().await.is_some() {}
        });
        *node.shared.input_out.lock().unwrap() = Some((1, tx));

        // A live Controller grant is legitimate roaming: spare the seat.
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_ctl".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        assert!(
            !node.reconcile_stranded_remote_seat(),
            "a live Controller grant must spare the seat"
        );

        // Grant gone: channel still open, no session anywhere. This is the
        // frozen state the watcher tick must rescue.
        *node.shared.active_input_tunnel.lock().unwrap() = None;
        assert!(
            node.reconcile_stranded_remote_seat(),
            "ghost roam (open channel, no grant) must be rescued"
        );
        assert_eq!(node.input_engine_seat(), CursorSeat::Local);
        assert!(!node.reconcile_stranded_remote_seat(), "idempotent");
    }

    /// Regression (production 2026-11-11 23:47:46, v0.2.14): with the
    /// persistent channel open but no Controller grant, the drive path
    /// crossed into Remote anyway — physical mouse dissociated, deltas
    /// shipped to the peer, no session anywhere. Entering remote roaming
    /// requires a grant; without one the crossing must stay local.
    #[tokio::test]
    async fn drive_crossing_without_controller_grant_stays_local() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("ghost-drive");

        // Persistent channel open (session released underneath it), no
        // grant, no grace deadline. Pair the bottom edge like the incident
        // (Windows bottom <-> Mac top); fast pushes (|dy| >= 6) cross the
        // redundancy band immediately.
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move {
            let mut rx = rx;
            while rx.recv().await.is_some() {}
        });
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        node.shared.input_policy.lock().unwrap().edge = Some("bottom".to_string());

        // Mirror the incident: the user pushes toward the paired edge.
        let _ = node
            .drive_input_delta(960, 1080, 2, 10, 1920, 1080)
            .unwrap();

        assert_eq!(
            node.input_engine_seat(),
            CursorSeat::Local,
            "no grant, no remote seat"
        );
        assert_ne!(
            *node.shared.input_seat.lock().unwrap(),
            Some(CursorSeat::Remote),
            "shared seat must not read remote without a grant"
        );
        assert!(
            !node.is_keyboard_armed(),
            "capture must stay disarmed without a grant"
        );

        // Now arm a Controller grant and push again: roaming works.
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_ctl".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: Some(tetherly_core::DisplayEdge::Bottom),
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        let _ = node
            .drive_input_delta(960, 1080, 2, 10, 1920, 1080)
            .unwrap();
        assert_eq!(
            node.input_engine_seat(),
            CursorSeat::Remote,
            "with a grant the push roams"
        );
    }

    #[tokio::test]
    async fn session_end_releases_stale_input_tunnel_grant() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("tunnel-release");

        let stale = ActiveInputTunnelSession {
            session_id: "tun_test".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Target,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: 1,
        };
        *node.shared.active_input_tunnel.lock().unwrap() = Some(stale);

        // Mid-screen motion (no edge involved) must NOT touch the
        // reverse-arming accumulator on the normal local path. Two events:
        // the arming accumulator diffs against the previous event position,
        // so the first event after a reset contributes nothing.
        let _ = node.drive_input_delta(956, 540, 4, 0, 1920, 1080).unwrap();
        let _ = node.drive_input_delta(960, 540, 4, 0, 1920, 1080).unwrap();
        let hijacked = node
            .shared
            .reverse_move_accum_px
            .load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            hijacked > 0,
            "stale Target tunnel must be demonstrably hijacking the drive path"
        );

        // Session end: the operator-ordered stop must clear the grant.
        node.input_stop().await.unwrap();
        assert!(
            node.active_tunnel_role().is_none(),
            "input_stop must release the input tunnel grant"
        );
        assert!(
            node.release_input_tunnel_local("idempotent second call")
                .is_none(),
            "releasing an already-cleared tunnel is a no-op"
        );

        // With the grant gone, local motion runs the normal path again —
        // the accumulator stays untouched.
        let _ = node.drive_input_delta(956, 540, 4, 0, 1920, 1080).unwrap();
        let _ = node.drive_input_delta(960, 540, 4, 0, 1920, 1080).unwrap();
        let after = node
            .shared
            .reverse_move_accum_px
            .load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            after, 0,
            "without a Target tunnel, local motion must not feed reverse arming"
        );
    }

    use tetherly_core::{
        EdgeNeighbor, TopologyStateFrame, TrustStore, TrustedPeer, TYPE_INPUT_CLIP_HINT,
    };

    #[tokio::test]
    async fn test_input_grace_period_buffering() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("input-grace");

        // 1. Initially local seat: send_input_events errors if channel closed
        let ev = InputEvent::move_to(1, 100, 200);
        assert!(node.send_input_events(vec![ev.clone()], "test").is_err());
        assert_eq!(node.shared.input_buffered_frames.lock().unwrap().len(), 0);

        // 2. Set engine seat to Remote:
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(1920, 540, 10, 0); // cross right edge
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }

        // 3. Now send_input_events should enter grace period and buffer the frames
        let res = node.send_input_events(vec![ev], "test");
        assert!(res.is_ok());
        assert!(node
            .shared
            .input_reconnect_deadline
            .lock()
            .unwrap()
            .is_some());
        assert_eq!(node.shared.input_buffered_frames.lock().unwrap().len(), 1);

        // 4. Input stop clears grace period and buffer
        let stop_res = node.input_stop().await;
        assert!(stop_res.is_ok());
        assert!(node
            .shared
            .input_reconnect_deadline
            .lock()
            .unwrap()
            .is_none());
        assert_eq!(node.shared.input_buffered_frames.lock().unwrap().len(), 0);
    }

    #[test]
    fn test_dual_input_sink_forwards_all_events_and_flushes_to_real_sink() {
        let real_sink = Arc::new(Mutex::new(MemorySink::default()));
        let dual = DualInputSink::new(Some(real_sink.clone()));
        let mut client = InputClient::new(dual);

        // 1. Enter and move
        client.apply(InputEvent::enter(1)).unwrap();
        client.apply(InputEvent::move_to(2, 500, 500)).unwrap();

        // 2. Press a modifier key and a mouse button
        client.apply(InputEvent::key(3, 0xA0, true, 0)).unwrap(); // VK_LSHIFT down
        client
            .apply(InputEvent::button(4, tetherly_core::BTN_LEFT, true))
            .unwrap(); // Left click down

        // Verify real sink received the down events
        {
            let guard = real_sink.lock().unwrap();
            assert_eq!(guard.cursor, (500, 500));
            assert_eq!(guard.buttons, tetherly_core::BTN_LEFT);
            assert_eq!(guard.keys_down, vec![0xA0]);
        }

        // 3. Leave event triggers release_all_inputs on both memory observer AND real sink
        client.apply(InputEvent::leave(5)).unwrap();

        {
            let guard = real_sink.lock().unwrap();
            // Verify real sink received key release and button release
            assert_eq!(guard.buttons, 0);
            assert!(guard.keys_down.is_empty());
            assert!(guard.applied.contains(&InputKind::Key {
                code: 0xA0,
                down: false,
                mods: 0
            }));
            assert!(guard.applied.contains(&InputKind::Button {
                mask: tetherly_core::BTN_LEFT,
                down: false
            }));
        }

        // 4. Focus again, hold a key, and trigger on_peer_gone (network disconnect)
        client.apply(InputEvent::enter(6)).unwrap();
        client.apply(InputEvent::key(7, 0xA2, true, 0)).unwrap(); // VK_LCONTROL down

        client.on_peer_gone();

        {
            let guard = real_sink.lock().unwrap();
            assert!(guard.keys_down.is_empty());
            assert!(guard.applied.contains(&InputKind::Key {
                code: 0xA2,
                down: false,
                mods: 0
            }));
        }
    }

    // Regression: a takeover demolished the peer side of the old channel but
    // `input_out` still held the dead sender, so `open_input` early-returned
    // and every later Enter+Move landed in a nobody-read queue — the
    // production "black hole". The probe must clear the dead slot so the
    // dial proceeds.
    #[tokio::test]
    async fn test_open_input_probe_clears_dead_channel() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("probe-dead");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("probe-dead-peer");
        let other_id = other.identity().device_id().clone();

        let (tx, rx) = tokio::sync::mpsc::channel(8);
        drop(rx);
        *node.shared.input_out.lock().unwrap() = Some((999, tx));

        // Unknown peer makes the post-probe dial fail; the assertion is that
        // the dead slot was cleared on the way there.
        assert!(node.open_input(&other_id).await.is_err());
        assert!(
            node.shared.input_out.lock().unwrap().is_none(),
            "dead channel slot must be cleared by the open_input probe"
        );
    }

    // The probe must leave a HEALTHY channel alone: a queued ClipHint means
    // a live reader, so open_input early-returns without churning a dial.
    #[tokio::test]
    async fn test_open_input_probe_keeps_healthy_channel() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("probe-alive");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("probe-alive-peer");
        let other_id = other.identity().device_id().clone();

        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        *node.shared.input_out.lock().unwrap() = Some((999, tx));

        assert!(node.open_input(&other_id).await.is_ok());
        {
            let guard = node.shared.input_out.lock().unwrap();
            assert!(guard.is_some(), "healthy channel must be kept");
        }
        let frame = rx.try_recv().expect("probe frame queued");
        assert_eq!(frame.ty, TYPE_INPUT_CLIP_HINT);
    }

    // Regression (phase5 flake): `/api/input/start` raced a dial already in
    // flight (LAN promotion / reconnect watcher). `open_input` lost the CAS,
    // returned Ok at once, and the API reported `channel_open: true` while
    // `input_out` was still empty. The settled variant must wait for the
    // in-flight dial and only then return.
    #[tokio::test]
    async fn test_open_input_settled_waits_for_inflight_dial() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("settled");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("settled-peer");
        let other_id = other.identity().device_id().clone();

        node.shared.input_dialing.store(true, Ordering::SeqCst);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let shared = node.shared.clone();
        let dialer = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            *shared.input_out.lock().unwrap() = Some((7, tx));
            shared.input_dialing.store(false, Ordering::SeqCst);
        });

        assert!(node.open_input_settled(&other_id).await.is_ok());
        assert!(
            node.input_channel_open_sync(),
            "must not return before the in-flight dial attached the channel"
        );
        dialer.await.unwrap();
    }

    // Regression: the target never applied the controller's mapped entry,
    // so its cursor stayed parked wherever the previous session left it.
    // A tunnel request carrying entry must place the cursor there.
    #[tokio::test]
    async fn test_tunnel_request_applies_proportional_entry() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("entry-apply");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("entry-peer");
        let peer_id = other.identity().device_id().clone();

        // Target display 1920x1080; the entry lands on the bottom edge.
        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);

        let frame = InputTunnelRequestFrame {
            session_id: "tun_entry_test".into(),
            client_device_id: peer_id.to_string(),
            requested_edge: Some(DisplayEdge::Top),
            entry_x: Some(960),
            entry_y: Some(2000), // out of range: must clamp to 1079
            timestamp_ms: 1,
        };
        node.receive_input_tunnel_request(&peer_id, frame).await;

        {
            let guard = node.shared.active_input_tunnel.lock().unwrap();
            let session = guard.as_ref().expect("tunnel session accepted");
            assert_eq!(session.role, InputTunnelRole::Target);
            assert_eq!(session.entry_x, Some(960));
            assert_eq!(session.entry_y, Some(1079), "entry must clamp to display");
        }
        let (sw, sh) = crate::platform::screen_size();
        let (vx, vy, vw, vh) = crate::platform::cached_virtual_desktop_bounds();
        let (px, py) = (
            960.clamp(0, sw.saturating_sub(1)),
            1079.clamp(0, sh.saturating_sub(1)),
        );
        let (exp_x, exp_y) = (
            Node::px_to_screen_units(px - vx, vw.max(1) as u32),
            Node::px_to_screen_units(py - vy, vh.max(1) as u32),
        );
        assert_eq!(
            node.shared.input_sink.lock().unwrap().cursor,
            (exp_x, exp_y),
            "cursor must be placed at the controller-mapped entry"
        );
    }

    // Regression (production 2026-11-12, v0.2.18): the TARGET side never
    // told the engine which shared edge the session sits on. A Windows box
    // with no input_policy.json kept the engine's default Right edge while
    // the real pair is bottom — the user's sustained push at the bottom
    // edge matched no zone in `maybe_auto_reverse` (which reads
    // `engine.edge()`) and was silently swallowed: zero crossing logs, zero
    // takeover attempts. The accept path must arm the engine with the
    // session's edge, so a sustained push at that edge fires the reverse
    // takeover.
    #[tokio::test]
    async fn test_tunnel_accept_sets_engine_edge_for_reverse_takeover() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("target-edge");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("target-edge-peer");
        let peer_id = other.identity().device_id().clone();

        // Windows production shape: 1920x1080, NO policy edge, topology
        // neighbor on the BOTTOM edge (win's neighbor below is the mac).
        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .neighbors
            .insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: peer_id.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
        assert!(
            node.input_policy().edge.is_none(),
            "test models the no-policy-edge production box"
        );

        // Seed the peer as live so the takeover attach can resolve it
        // (unreachable addr is fine — the Controller flip in the pre-arm
        // happens before any wire I/O).
        node.shared.live.lock().unwrap().insert(
            peer_id.clone(),
            crate::runtime::trust::LivePeer {
                device_id: peer_id.clone(),
                name: "peer".into(),
                platform: "test".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: Some(45719),
                screen_port: None,
                caps: Vec::new(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
        );

        // The mac's takeover request names the edge IT crossed — its own
        // Top (the mac sits below windows; crossing Top enters windows).
        // The accept path must INVERT it: windows' shared edge is Bottom,
        // the opposite side of the same physical boundary (production
        // 2026-11-12: v0.2.22 armed the engine with Top as sent and the
        // bottom-edge reverse takeover could never fire).
        let frame = InputTunnelRequestFrame {
            session_id: "tun_target_edge".into(),
            client_device_id: peer_id.to_string(),
            requested_edge: Some(DisplayEdge::Top),
            entry_x: None,
            entry_y: None,
            timestamp_ms: 1,
        };
        node.receive_input_tunnel_request(&peer_id, frame).await;

        {
            let guard = node.shared.active_input_tunnel.lock().unwrap();
            let session = guard.as_ref().expect("tunnel session accepted");
            assert_eq!(session.role, InputTunnelRole::Target);
        }
        // The engine edge must now be the INVERTED request edge (Bottom) —
        // NOT the request as sent (Top) and NOT the default Right.
        {
            let engine = node.shared.input_engine.lock().unwrap();
            assert_eq!(
                engine.edge(),
                tetherly_core::ScreenEdge::Bottom,
                "accept must arm the engine with the target-side shared edge (request inverted)"
            );
        }
        assert_eq!(
            node.shared.input_peer.lock().unwrap().as_ref(),
            Some(&peer_id),
            "input_peer must be seeded so the drive-path topology fallback resolves"
        );

        // End-to-end drive check: with the engine armed for Bottom, a
        // sustained push into the BOTTOM edge must fire the reverse
        // takeover. Distance arming first (~1/4 screen of traversal, the
        // same sequence a real hand produces), then a dwell at the boundary
        // — one into-edge event opens the dwell, the OS-clamped zero-delta
        // tail continues it (win hook clamp behavior).
        let mut positions: Vec<(i32, i32)> = (350..=700).rev().map(|y| (960, y)).collect();
        positions.push((960, 1070)); // boundary approach
        positions.push((960, 1079)); // into-edge event (dy>0): opens the dwell
        for _ in 0..20 {
            positions.push((960, 1079)); // clamped tail: zero-delta, dwell continues
        }
        let mut prev: Option<(i32, i32)> = None;
        for (i, (x, y)) in positions.iter().enumerate() {
            let (dx, dy) = match prev {
                Some((lx, ly)) => (x - lx, y - ly),
                None => (0, 0),
            };
            prev = Some((*x, *y));
            let _ = node
                .drive_input_delta(*x, *y, dx, dy, 1920, 1080)
                .expect("reverse path must not error");
            // Pace the clamped tail so the dwell crosses delay_ms (100ms
            // default) while every gap stays inside TOUCH_GAP_MS (150ms).
            if i >= positions.len() - 22 {
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
        }
        // The takeover must have FIRED (same observable as the win→mac
        // zero-delta regression): the stamp happens the instant the dwell
        // completes. On the pre-fix code the engine edge was Right, the
        // bottom push matched no zone, and the dwell never armed.
        let fired = std::iter::repeat_n((), 100)
            .find(|_| node.shared.last_auto_reverse.lock().unwrap().is_some())
            .is_some();
        assert!(
            fired,
            "with the accept-armed edge, the sustained bottom-edge push must fire the reverse takeover"
        );
    }

    // Production 2026-11-12 (v0.2.23): the entry placement parks the cursor
    // ON the shared edge, so the natural reverse gesture — push straight
    // down from where the cursor already sits — accumulates ~0 coordinate
    // travel (the OS clamps at height-1; dy collapses to zero) and the 300px
    // distance gate never armed. The old code hard-vetoed there AND reset
    // the dwell: every push died in the blocked branch, silently. The
    // two-tier gate lets an UN-ARMED mouse fire after a LONG contiguous
    // dwell, so this exact production shape must now trigger.
    #[tokio::test]
    async fn test_auto_reverse_fires_unarmed_long_dwell_from_parked_edge() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("rev-unarmed");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rev-unarmed-peer");
        let peer_id = other.identity().device_id().clone();

        node.shared.live.lock().unwrap().insert(
            peer_id.clone(),
            crate::runtime::trust::LivePeer {
                device_id: peer_id.clone(),
                name: "peer".into(),
                platform: "test".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: Some(45719),
                screen_port: None,
                caps: Vec::new(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
        );
        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);
        node.set_input_policy(crate::store::InputTunnelPolicy {
            edge: Some("bottom".into()),
            ..crate::store::InputTunnelPolicy::default()
        })
        .expect("policy set");
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .neighbors
            .insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: peer_id.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
        let now = node.shared.clock.unix_ms();
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_unarmed".into(),
            peer_id: peer_id.to_string(),
            role: InputTunnelRole::Target,
            requested_edge: Some(DisplayEdge::Top),
            entry_x: Some(960),
            entry_y: Some(1079),
            capture_width: Some(1920),
            capture_height: Some(1080),
            started_at_ms: now,
            last_activity_ms: now,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        // Zone warmup (v0.2.27): one interior event proves the cursor
        // entered the screen — the fixed production flow is enter → move
        // into the screen → push back to the edge. Without it the zone
        // gate would (correctly) hold the dwell disarmed. The accumulator
        // is zeroed afterwards so the gesture stays in the UN-ARMED tier
        // the test exists to pin.
        let _ = node
            .drive_input_delta(960, 400, 0, -679, 1920, 1080)
            .expect("reverse path must not error");
        assert!(
            node.shared.reverse_zone_dirty.load(Ordering::SeqCst),
            "an interior event must open the zone gate"
        );
        node.shared.reverse_move_accum_px.store(0, Ordering::SeqCst);
        // The warmup's 679px jump also lands in the position accumulator;
        // drop it so the boundary push below stays in the UN-ARMED tier
        // this test pins (a fresh session carries no traversal).
        *node.shared.reverse_last_pos.lock().unwrap() = None;

        // Phase 1 — production dead shape: push at the parked edge with NO
        // traversal first. Short burst (4 events, ~40ms): under the old
        // code this died in the blocked branch; under the new code the
        // un-armed dwell needs 600ms, so the takeover must NOT fire yet.
        let mut prev: Option<(i32, i32)> = None;
        for (x, y) in [(960, 1079), (960, 1079), (960, 1079), (960, 1079)] {
            let (dx, dy) = match prev {
                Some((lx, ly)) => (x - lx, y - ly),
                None => (0, 0),
            };
            prev = Some((x, y));
            let _ = node
                .drive_input_delta(x, y, dx, dy, 1920, 1080)
                .expect("reverse path must not error");
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_none(),
            "a brief un-armed push must not fire the takeover (long-dwell gate)"
        );

        // Phase 2 — same gesture, held: keep the contiguous boundary
        // stream going until the 600ms un-armed dwell completes.
        for _ in 0..70 {
            let (x, y) = (960, 1079);
            let (dx, dy) = match prev {
                Some((lx, ly)) => (x - lx, y - ly),
                None => (0, 0),
            };
            prev = Some((x, y));
            let _ = node
                .drive_input_delta(x, y, dx, dy, 1920, 1080)
                .expect("reverse path must not error");
            std::thread::sleep(std::time::Duration::from_millis(12));
            if node.shared.last_auto_reverse.lock().unwrap().is_some() {
                return;
            }
        }
        panic!(
            "a sustained un-armed push from the parked edge must fire the takeover after the long dwell"
        );
    }

    // Production dead shape (2026-11-12, v0.2.24 postmortem): the Windows
    // LL mouse hook fires only when the cursor MOVES. Entry placement parks
    // the cursor ON the shared edge, the OS clamps it there, and a continued
    // physical push produces NO further events — every push logged exactly
    // one dwell tick ("requiring long dwell") and the 600ms gate starved.
    // The v0.2.24 test above drives a synthetic event stream, which the real
    // OS never delivers; THIS test reproduces the true shape: ONE physical
    // event opens the dwell and records the anchor, then total silence from
    // the OS. The pinned heartbeat must carry the dwell to completion alone.
    #[tokio::test]
    async fn test_auto_reverse_pinned_heartbeat_fires_from_single_pinned_touch() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("rev-hb");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rev-hb-peer");
        let peer_id = other.identity().device_id().clone();

        node.shared.live.lock().unwrap().insert(
            peer_id.clone(),
            crate::runtime::trust::LivePeer {
                device_id: peer_id.clone(),
                name: "peer".into(),
                platform: "test".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: Some(45720),
                screen_port: None,
                caps: Vec::new(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
        );
        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);
        node.set_input_policy(crate::store::InputTunnelPolicy {
            edge: Some("bottom".into()),
            ..crate::store::InputTunnelPolicy::default()
        })
        .expect("policy set");
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .neighbors
            .insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: peer_id.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
        let now = node.shared.clock.unix_ms();
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_hb".into(),
            peer_id: peer_id.to_string(),
            role: InputTunnelRole::Target,
            requested_edge: Some(DisplayEdge::Top),
            entry_x: Some(960),
            entry_y: Some(1079),
            capture_width: Some(1920),
            capture_height: Some(1080),
            started_at_ms: now,
            last_activity_ms: now,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        // temp_test_node never runs run(), so the heartbeat must be started
        // exactly as the runtime starts it.
        node.spawn_reverse_pinned_heartbeat();

        // Zone warmup (v0.2.27): one interior event proves the cursor
        // entered the screen (the fixed production flow: enter → move into
        // the screen → push back). Without it the zone gate would
        // (correctly) keep the heartbeat from completing the dwell.
        let _ = node
            .drive_input_delta(960, 400, 0, -679, 1920, 1080)
            .expect("reverse path must not error");
        assert!(
            node.shared.reverse_zone_dirty.load(Ordering::SeqCst),
            "an interior event must open the zone gate"
        );
        // The warmup's 679px jump would arm the distance gate and kill the
        // zero-delta pinned leniency at the clamp; drop the traversal so
        // the pinned touch below stays in the UN-ARMED tier this test pins.
        node.shared.reverse_move_accum_px.store(0, Ordering::SeqCst);
        *node.shared.reverse_last_pos.lock().unwrap() = None;

        // Phase 1 — the production shape verbatim: ONE pinned boundary event
        // (dy=0 inside the clamp band). It opens the dwell and records the
        // heartbeat anchor; the takeover must not fire yet.
        let _ = node
            .drive_input_delta(960, 1079, 0, 0, 1920, 1080)
            .expect("reverse path must not error");
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_none(),
            "a single pinned touch must not fire immediately (dwell gate)"
        );

        // Phase 2 — OS silence: the cursor is clamped, NO further physical
        // events exist. Only the 30ms heartbeat keeps the dwell contiguous
        // across the 600ms un-armed gate; it must fire the takeover from
        // the anchor. (Async sleep so the current-thread runtime keeps
        // polling the heartbeat task — the production task runs beside the
        // hook thread the same way.)
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if node.shared.last_auto_reverse.lock().unwrap().is_some() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the pinned heartbeat must complete the dwell with no further physical events"
            );
        }
    }

    // v0.2.27 regression (production 18:16): the entry placement parks the
    // incoming cursor ON the shared edge — inside the reverse-trigger zone.
    // Micro hand jitter at the parked position armed the gap-continuity
    // dwell and the pinned heartbeat (v0.2.25) carried it to completion,
    // bouncing the session back to Windows 7s after the user's push had
    // landed (accum_px=0). The zone gate must hold the dwell disarmed for
    // the whole un-armed dwell window when the cursor never entered the
    // screen — jitter stays inside the y>=height-2 clamp core here, so no
    // event ever proves interior presence.
    #[tokio::test]
    async fn test_entry_parked_edge_micro_jitter_cannot_arm_reverse_dwell() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("rev-jitter");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rev-jitter-peer");
        let peer_id = other.identity().device_id().clone();

        node.shared.live.lock().unwrap().insert(
            peer_id.clone(),
            crate::runtime::trust::LivePeer {
                device_id: peer_id.clone(),
                name: "peer".into(),
                platform: "test".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: Some(45721),
                screen_port: None,
                caps: Vec::new(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
        );
        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);
        node.set_input_policy(crate::store::InputTunnelPolicy {
            edge: Some("bottom".into()),
            ..crate::store::InputTunnelPolicy::default()
        })
        .expect("policy set");
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .neighbors
            .insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: peer_id.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
        let now = node.shared.clock.unix_ms();
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_jitter".into(),
            peer_id: peer_id.to_string(),
            role: InputTunnelRole::Target,
            requested_edge: Some(DisplayEdge::Top),
            entry_x: Some(960),
            entry_y: Some(1079),
            capture_width: Some(1920),
            capture_height: Some(1080),
            started_at_ms: now,
            last_activity_ms: now,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        node.spawn_reverse_pinned_heartbeat();

        // Sustained ±1px jitter at the parked clamp point (1079 stays in the
        // y>=height-2 core on every event), paced past the 600ms un-armed
        // dwell. Async sleep so the heartbeat task keeps ticking alongside.
        let jitter = [(0, 0), (0, -1), (0, 1), (0, -1), (0, 1), (0, -1), (0, 1)];
        for _ in 0..8 {
            for (jx, jy) in jitter {
                let (x, y) = (960 + jx, (1079 + jy).clamp(0, 1079));
                let _ = node
                    .drive_input_delta(x, y, 0, jy, 1920, 1080)
                    .expect("reverse path must not error");
                tokio::time::sleep(std::time::Duration::from_millis(12)).await;
            }
            assert!(
                node.shared.last_auto_reverse.lock().unwrap().is_none(),
                "jitter at the parked entry position must never arm the reverse dwell"
            );
        }
        assert!(
            !node.shared.reverse_zone_dirty.load(Ordering::SeqCst),
            "no event left the trigger zone, so the gate must still be closed"
        );
    }

    // Inversion symmetry (production 2026-11-12, v0.2.22): the accept path
    // must arm the engine with the request's OPPOSITE edge, whichever
    // direction the pair runs. The mac→win regression above covers Top
    // request → Bottom target; this one covers the mirrored Bottom request
    // → Top target (the reverse takeover's own attach: windows crossed its
    // Bottom into the mac, whose shared edge is Top). With the request
    // applied as sent the mac's engine would sit on Bottom and the mac's
    // own top-edge return push would silently match no zone — the same
    // freeze one level flipped.
    #[tokio::test]
    async fn test_tunnel_accept_inverts_request_edge_bottom_request() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("edge-inv-b");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("edge-inv-b-peer");
        let peer_id = other.identity().device_id().clone();

        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .neighbors
            .insert(
                DisplayEdge::Top,
                EdgeNeighbor {
                    peer_id: peer_id.to_string(),
                    peer_edge: DisplayEdge::Bottom,
                    offset: 0,
                },
            );
        assert!(
            node.input_policy().edge.is_none(),
            "test models the no-policy-edge production box"
        );

        // The takeover's request: the controller (windows) crossed ITS
        // Bottom edge into the mac.
        let frame = InputTunnelRequestFrame {
            session_id: "tun_edge_inv".into(),
            client_device_id: peer_id.to_string(),
            requested_edge: Some(DisplayEdge::Bottom),
            entry_x: None,
            entry_y: None,
            timestamp_ms: 1,
        };
        node.receive_input_tunnel_request(&peer_id, frame).await;

        {
            let engine = node.shared.input_engine.lock().unwrap();
            assert_eq!(
                engine.edge(),
                tetherly_core::ScreenEdge::Top,
                "accept must invert the request: Bottom crossed by the controller = Top on this side"
            );
        }
    }

    // Wire-level regression: the attach frame must carry the entry coords to
    // the target's session (forward auto_link path sends them; auto-reverse
    // now computes them too — see maybe_auto_reverse).
    #[tokio::test]
    async fn test_tunnel_attach_transmits_entry_to_target() {
        use crate::runtime::clipboard_policy_tests::temp_test_node;

        let (a, _dir_a) = temp_test_node("attach_entry_a");
        let (b, _dir_b) = temp_test_node("attach_entry_b");

        let now = 1u64;
        for (node, peer) in [(&a, &b), (&b, &a)] {
            let tp = TrustedPeer {
                device_id: peer.identity().device_id().clone(),
                id_pk: *peer.identity().id_pk(),
                n_pk: *peer.identity().n_pk(),
                alias: "peer".into(),
                paired_at: now,
                revoked: false,
            };
            node.shared
                .trust
                .lock()
                .expect("trust")
                .put(tp)
                .expect("seed trust");
        }

        b.spawn_listeners().await.expect("spawn b listeners");
        let b_addr = b.control_addr();
        a.dial(b_addr).await.expect("a dials b");
        b.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);

        let b_id = b.identity().device_id().to_string();
        a.input_tunnel_attach(&b_id, Some(DisplayEdge::Bottom), Some(123), Some(456))
            .await
            .expect("attach accepted");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let session = b.shared.active_input_tunnel.lock().unwrap().clone();
            match session {
                Some(s) => {
                    assert_eq!(s.role, InputTunnelRole::Target);
                    assert_eq!(s.entry_x, Some(123), "entry x must survive the wire");
                    assert_eq!(s.entry_y, Some(456), "entry y must survive the wire");
                    break;
                }
                None => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "target never recorded the tunnel session with entry"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }
        }
    }

    // Regression (root-fix D): with the channel closed and no grace, an
    // edge push must SELF-HEAL — kick a dial via reconnect_target_peer —
    // instead of silently eating the event until the watcher tick.
    #[tokio::test]
    async fn test_crossing_guard_self_heal_dials() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("guard-heal");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("guard-peer");
        let peer_id = other.identity().device_id().clone();

        // Seed the peer as live (unreachable addr is fine: the spawned dial
        // fails asynchronously; the assertion is that the heal fired).
        node.shared.live.lock().unwrap().insert(
            peer_id.clone(),
            crate::runtime::trust::LivePeer {
                device_id: peer_id.clone(),
                name: "peer".into(),
                platform: "test".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: Some(45719),
                screen_port: None,
                caps: Vec::new(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
        );

        assert!(!node.input_channel_open_sync());
        let res = node
            .drive_input_delta(10, 10, 1, 0, 100, 50)
            .expect("guard must not error");
        assert_eq!(res, None, "no crossing while channel closed");
        // The heal dial CAS must be held (or already finished) — poll briefly.
        let saw_dialing = std::iter::repeat_n((), 50)
            .find(|_| node.shared.input_dialing.load(Ordering::SeqCst))
            .is_some();
        assert!(
            saw_dialing || !node.input_channel_open_sync(),
            "guard must trigger a heal dial (or keep the channel closed, never wedge)"
        );
    }

    // Regression (v0.2.1 field failure): the gesture-forwarding guard required
    // an active tunnel/remote-session slot, but a BARE input channel
    // controller (edge-crossing roam; deploy-window peer-gone cleared the
    // slot) owns no slot — its swipe was permanently rejected while the
    // mouse/keyboard kept working. The source of truth is the ENGINE SEAT;
    // only the controlled side (tunnel Target / receiving session) is
    // suppressed.
    #[tokio::test]
    async fn test_gesture_swipe_forwards_on_bare_channel_control() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-bare");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-peer");

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(other.identity().device_id().clone());

        // Bare-channel controller: engine seat Remote, NO tunnel slot, NO
        // remote_session slot. The old guard rejected here — must not.
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0); // cross right edge -> Remote
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }
        assert!(node.active_tunnel_role().is_none());
        assert!(!node.remote_session_active());

        // direction<0 = AppSwitchPrev in the DEFAULT per_swipe mode: the
        // complete Shift+Alt+Tab+ups sequence — one committed reverse switch
        // per swipe.
        node.drive_gesture_swipe(-1)
            .expect("controller swipe must forward");
        let shift_down = rx.recv().await.expect("Shift down queued");
        let ev = InputEvent::from_frame(&shift_down).expect("frame is an input event");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA0,
                    down: true,
                    ..
                }
            ),
            "first event of a forwarded left-swipe must be Shift down, got {:?}",
            ev.kind
        );
        let alt_down = rx.recv().await.expect("Alt down queued");
        let ev = InputEvent::from_frame(&alt_down).expect("frame is an input event");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA4,
                    down: true,
                    ..
                }
            ),
            "second event must be Alt down, got {:?}",
            ev.kind
        );
        // The full per-swipe burst ends with BOTH modifier ups.
        let mut saw_alt_up = false;
        while let Ok(frame) = rx.try_recv() {
            let ev = InputEvent::from_frame(&frame).expect("frame is an input event");
            if matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA4,
                    down: false,
                    ..
                }
            ) {
                saw_alt_up = true;
            }
        }
        assert!(
            saw_alt_up,
            "per_swipe mode commits within the swipe (Alt up)"
        );
    }

    // Vertical swipe (direction 0) forwards Win+Tab — Task View, the Mission
    // Control counterpart. The raw VK pair must survive verbatim: it is
    // deliberately NOT routed through the keymap (mac_to_windows would remap
    // Meta->Ctrl, turning it into a browser tab switch).
    #[tokio::test]
    async fn test_gesture_swipe_vertical_forwards_win_tab() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-vswipe");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-vpeer");

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(other.identity().device_id().clone());

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }

        node.drive_gesture_swipe(0)
            .expect("vertical swipe must forward");

        let win_down = rx.recv().await.expect("Win down queued");
        let ev = InputEvent::from_frame(&win_down).expect("frame is an input event");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x5B,
                    down: true,
                    ..
                }
            ),
            "first event of a vertical swipe must be Win down, got {:?}",
            ev.kind
        );
        let tab_down = rx.recv().await.expect("Tab down queued");
        let ev = InputEvent::from_frame(&tab_down).expect("frame is an input event");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x09,
                    down: true,
                    ..
                }
            ),
            "second event must be Tab down, got {:?}",
            ev.kind
        );
    }

    // Rewriting the gesture map changes what a swipe injects: remapping the
    // vertical swipe to `none` must silence it (no frames), and remapping a
    // horizontal swipe to `desktop_right` must emit Win+Ctrl+Right.
    #[tokio::test]
    async fn test_gesture_map_remap_changes_injected_sequence() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-remap");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-rpeer");

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(other.identity().device_id().clone());

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }

        // Silenced: map the vertical swipe to `none`.
        {
            let mut map = node.shared.gesture_map.lock().unwrap();
            map.swipe4_up = tetherly_core::gesture_map::GestureAction::None;
        }
        node.drive_gesture_swipe(0)
            .expect("no-op swipe is not an error");
        assert!(
            rx.try_recv().is_err(),
            "a `none`-mapped gesture must inject nothing"
        );

        // Remapped: map the right-swipe to desktop_right (Win+Ctrl+Right).
        {
            let mut map = node.shared.gesture_map.lock().unwrap();
            map.swipe4_right = tetherly_core::gesture_map::GestureAction::DesktopRight;
        }
        node.drive_gesture_swipe(1)
            .expect("remapped swipe must forward");
        let first = rx.recv().await.expect("Win down queued");
        let ev = InputEvent::from_frame(&first).expect("frame is an input event");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x5B,
                    down: true,
                    ..
                }
            ),
            "desktop_right must start with Win down, got {:?}",
            ev.kind
        );
    }

    // The controlled side must never inject an app switch into its own
    // controller: tunnel role Target is suppressed even in the Remote seat.
    #[tokio::test]
    async fn test_gesture_swipe_suppressed_on_tunnel_target() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-tgt");

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }
        let now = node.shared.clock.unix_ms();
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_test".into(),
            peer_id: "tdev_peer".into(),
            role: InputTunnelRole::Target,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: now,
            last_activity_ms: now,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        node.drive_gesture_swipe(1)
            .expect("suppression is not an error");
        assert!(
            rx.try_recv().is_err(),
            "target-side swipe must not queue any injected key"
        );
    }

    // An ADR-138 session that is DRIVING this node (SessionTarget) is the
    // same controlled side: suppressed.
    #[tokio::test]
    async fn test_gesture_swipe_suppressed_on_receiving_session() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-recv");

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }
        let now = node.shared.clock.unix_ms();
        let mut sm = RemoteSessionStateMachine::new();
        let _ = sm.request_received();
        let _ = sm.accepted();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "ses_test".into(),
                peer_id: "tdev_peer".into(),
                role: InputTunnelRole::SessionTarget,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: now,
                last_activity_ms: now,
            },
            machine: sm,
            embedded: false,
        });

        node.drive_gesture_swipe(-1)
            .expect("suppression is not an error");
        assert!(
            rx.try_recv().is_err(),
            "receiving-session swipe must not queue any injected key"
        );
    }

    // DEFAULT mode (per_swipe): each swipe injects the COMPLETE
    // Alt down / Tab tap / Alt up sequence — one committed switch per swipe,
    // the classic single-step behavior (and the shipped default). The chord
    // machinery must stay entirely out of the way: no held state, second
    // swipe is another full sequence, not a bare Tab tap.
    #[tokio::test]
    async fn test_gesture_per_swipe_default_commits_every_swipe() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-psdef");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-pspeer");
        let peer_id = other.identity().device_id().clone();

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(peer_id);

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
        }

        // Default map ships per_swipe — assert it so this test tracks the
        // contract, not the field.
        assert_eq!(
            node.gesture_map().app_switch_mode,
            tetherly_core::gesture_map::AppSwitchMode::PerSwipe
        );

        // First swipe: Alt down … Alt up within the SAME burst.
        node.drive_gesture_swipe(1).expect("first swipe");
        let alt_down = rx.recv().await.expect("Alt down");
        assert!(matches!(
            InputEvent::from_frame(&alt_down).unwrap().kind,
            InputKind::Key {
                code: 0xA4,
                down: true,
                ..
            }
        ));
        let mut saw_alt_up = false;
        let mut saw_tab = false;
        while let Ok(frame) = rx.try_recv() {
            let ev = InputEvent::from_frame(&frame).unwrap();
            if matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x09,
                    down: true,
                    ..
                }
            ) {
                saw_tab = true;
            }
            if matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA4,
                    down: false,
                    ..
                }
            ) {
                saw_alt_up = true;
            }
        }
        assert!(saw_tab, "per-swipe burst contains the Tab tap");
        assert!(
            saw_alt_up,
            "per_swipe commits immediately: Alt up lands in the same swipe"
        );

        // Second swipe: another COMPLETE sequence (Alt down again), not a
        // bare Tab tap — the sticky chord is inert in this mode.
        node.drive_gesture_swipe(1).expect("second swipe");
        let alt_down2 = rx.recv().await.expect("second Alt down");
        assert!(matches!(
            InputEvent::from_frame(&alt_down2).unwrap().kind,
            InputKind::Key {
                code: 0xA4,
                down: true,
                ..
            }
        ));
    }

    // Mode switch at runtime: switching the map to sticky_chord changes what
    // the NEXT swipe injects, and the mode + table persist to disk.
    #[tokio::test]
    async fn test_gesture_mode_switch_changes_next_swipe() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-modesw");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-mspeer");
        let peer_id = other.identity().device_id().clone();

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(peer_id);

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
        }

        // Opt into the sticky chord.
        node.set_gesture_map(tetherly_core::gesture_map::GestureMap {
            app_switch_mode: tetherly_core::gesture_map::AppSwitchMode::StickyChord,
            ..Default::default()
        })
        .expect("switch to sticky");

        // First swipe: Alt down HELD (no Alt-up in the burst).
        node.drive_gesture_swipe(1).expect("chord first swipe");
        let alt_down = rx.recv().await.expect("Alt down");
        assert!(matches!(
            InputEvent::from_frame(&alt_down).unwrap().kind,
            InputKind::Key {
                code: 0xA4,
                down: true,
                ..
            }
        ));
        while let Ok(frame) = rx.try_recv() {
            let ev = InputEvent::from_frame(&frame).unwrap();
            assert!(
                !matches!(
                    ev.kind,
                    InputKind::Key {
                        code: 0xA4,
                        down: false,
                        ..
                    }
                ),
                "sticky_chord mode must NOT commit on the swipe"
            );
        }

        // Persistence: the saved file carries the mode.
        let saved: tetherly_core::gesture_map::GestureMap = serde_json::from_slice(
            &std::fs::read(dir.join(crate::store::GESTURE_MAP_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            saved.app_switch_mode,
            tetherly_core::gesture_map::AppSwitchMode::StickyChord
        );

        // Switch back to per_swipe: the held chord is COMMITTED out while
        // the channel is still alive (best-effort Alt-up first), then the
        // next swipe is a full per_swipe sequence again.
        node.set_gesture_map(tetherly_core::gesture_map::GestureMap::default())
            .expect("switch back to per_swipe");
        let commit_up = rx.recv().await.expect("mode-flip commit Alt up");
        assert!(matches!(
            InputEvent::from_frame(&commit_up).unwrap().kind,
            InputKind::Key {
                code: 0xA4,
                down: false,
                ..
            }
        ));
        node.drive_gesture_swipe(1).expect("per_swipe swipe");
        let alt_down2 = rx.recv().await.expect("second Alt down");
        assert!(matches!(
            InputEvent::from_frame(&alt_down2).unwrap().kind,
            InputKind::Key {
                code: 0xA4,
                down: true,
                ..
            }
        ));
    }

    // Sticky app-switch chord (macOS continuity semantics on a Windows
    // target): the first swipe holds Alt with a Tab tap, an extending swipe
    // injects ONLY a Tab tap (no Alt re-press/release — the Windows commit
    // key is Alt-up, so per-swipe full sequences bounce between two windows),
    // and a direction flip holds Shift for the rest of the chord.
    #[tokio::test]
    async fn test_gesture_sticky_chord_extends_with_pure_tab() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-sticky");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-speer");
        let peer_id = other.identity().device_id().clone();

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(peer_id);

        // The chord participates only in sticky_chord mode; the default
        // per_swipe keeps the classic commit-every-swipe shape. Opt in.
        node.set_gesture_map(tetherly_core::gesture_map::GestureMap {
            app_switch_mode: tetherly_core::gesture_map::AppSwitchMode::StickyChord,
            ..Default::default()
        })
        .expect("mode opt-in");

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }

        // First swipe (right): Alt down + Tab tap (the default map sends
        // AppSwitchNext on right; direction>0 = right = AppSwitchNext chord).
        node.drive_gesture_swipe(1).expect("first swipe forwards");
        let alt_down = rx.recv().await.expect("Alt down queued");
        let ev = InputEvent::from_frame(&alt_down).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA4,
                    down: true,
                    ..
                }
            ),
            "chord starts with Alt down, got {:?}",
            ev.kind
        );
        let tab_down = rx.recv().await.expect("Tab down queued");
        let ev = InputEvent::from_frame(&tab_down).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x09,
                    down: true,
                    ..
                }
            ),
            "then Tab down, got {:?}",
            ev.kind
        );
        let tab_up = rx.recv().await.expect("Tab up queued");
        let ev = InputEvent::from_frame(&tab_up).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x09,
                    down: false,
                    ..
                }
            ),
            "then Tab up, got {:?}",
            ev.kind
        );
        assert!(
            rx.try_recv().is_err(),
            "NO Alt-up after the first swipe: the chord must hold (Windows Alt-up commits the switch, which would bounce back)"
        );

        // Second swipe, same direction, within the silence window: ONLY a
        // Tab tap — the held Alt must be untouched.
        node.drive_gesture_swipe(1).expect("extending swipe");
        let tab2_down = rx.recv().await.expect("second Tab down");
        let ev = InputEvent::from_frame(&tab2_down).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x09,
                    down: true,
                    ..
                }
            ),
            "extending swipe must start with Tab down (no Alt re-press), got {:?}",
            ev.kind
        );
        let tab2_up = rx.recv().await.expect("second Tab up");
        let ev = InputEvent::from_frame(&tab2_up).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x09,
                    down: false,
                    ..
                }
            ),
            "extending swipe Tab up, got {:?}",
            ev.kind
        );
        assert!(
            rx.try_recv().is_err(),
            "extending swipe must not touch the held Alt"
        );

        // Reverse direction: Shift goes down and STAYS (held) — the third
        // event after the flip must still walk backwards.
        node.drive_gesture_swipe(-1).expect("direction flip");
        let shift_down = rx.recv().await.expect("Shift down");
        let ev = InputEvent::from_frame(&shift_down).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA0,
                    down: true,
                    ..
                }
            ),
            "flip must hold Shift, got {:?}",
            ev.kind
        );
        let tab3_down = rx.recv().await.expect("third Tab down");
        let ev = InputEvent::from_frame(&tab3_down).expect("frame");
        assert!(matches!(
            ev.kind,
            InputKind::Key {
                code: 0x09,
                down: true,
                ..
            }
        ));
    }

    // Silence commit: a chord older than the silence window is committed by
    // the watcher's input_tunnel_status tick — key-UPs injected so the
    // Windows overlay closes even when no further input arrives.
    #[tokio::test]
    async fn test_gesture_sticky_chord_commits_on_silence() {
        let (node, _dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "gesture-commit",
                1_000,
            );
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-cpeer");
        let peer_id = other.identity().device_id().clone();

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(peer_id);

        // The chord participates only in sticky_chord mode; the default
        // per_swipe keeps the classic commit-every-swipe shape. Opt in.
        node.set_gesture_map(tetherly_core::gesture_map::GestureMap {
            app_switch_mode: tetherly_core::gesture_map::AppSwitchMode::StickyChord,
            ..Default::default()
        })
        .expect("mode opt-in");

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
        }
        node.drive_gesture_swipe(1).expect("first swipe");
        // Drain the chord-start events (Alt down, Tab down, Tab up).
        while let Ok(_frame) = rx.try_recv() {}

        // Advance the wall clock past the silence window and tick the
        // watcher: the held Alt must get its key-UP.
        clock.set(1_000 + 2_000);
        let _status = node.input_tunnel_status();
        let alt_up = rx.recv().await.expect("Alt up on silence commit");
        let ev = InputEvent::from_frame(&alt_up).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA4,
                    down: false,
                    ..
                }
            ),
            "silence commit must release Alt, got {:?}",
            ev.kind
        );
        assert!(rx.try_recv().is_err(), "commit is exactly one Alt-up");

        // A swipe after the commit starts a FRESH chord (Alt down again).
        node.drive_gesture_swipe(1).expect("fresh chord");
        let alt_down = rx.recv().await.expect("fresh Alt down");
        let ev = InputEvent::from_frame(&alt_down).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA4,
                    down: true,
                    ..
                }
            ),
            "post-commit swipe must start a fresh chord, got {:?}",
            ev.kind
        );
    }

    // A real keystroke while the chord holds Alt commits the chord first:
    // the Alt-up lands BEFORE the keystroke (typing into the Alt+Tab overlay
    // would do something entirely different from typing).
    #[tokio::test]
    async fn test_gesture_sticky_chord_commits_before_real_key() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gesture-key");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-kpeer");
        let peer_id = other.identity().device_id().clone();

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(peer_id);

        // The chord participates only in sticky_chord mode; the default
        // per_swipe keeps the classic commit-every-swipe shape. Opt in.
        node.set_gesture_map(tetherly_core::gesture_map::GestureMap {
            app_switch_mode: tetherly_core::gesture_map::AppSwitchMode::StickyChord,
            ..Default::default()
        })
        .expect("mode opt-in");

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
        }
        node.drive_gesture_swipe(1).expect("first swipe");
        while let Ok(_frame) = rx.try_recv() {}

        node.drive_input_key(0x1B, true).expect("real key");
        let alt_up = rx.recv().await.expect("Alt up before the key");
        let ev = InputEvent::from_frame(&alt_up).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA4,
                    down: false,
                    ..
                }
            ),
            "real key must be preceded by the chord's Alt-up, got {:?}",
            ev.kind
        );
        let esc_down = rx.recv().await.expect("Esc down after commit");
        let ev = InputEvent::from_frame(&esc_down).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0x1B,
                    down: true,
                    ..
                }
            ),
            "the real keystroke follows the commit, got {:?}",
            ev.kind
        );
    }

    // Symmetric to the real-key path: a real CLICK while the chord holds Alt
    // must commit first (Alt-up before the button down), or the click lands
    // on the Alt+Tab overlay instead of the target the user sees.
    #[tokio::test]
    async fn test_gesture_sticky_chord_commits_before_real_button() {
        let (node, _dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-bcommit");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("gesture-bcpeer");
        let peer_id = other.identity().device_id().clone();

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(peer_id);

        node.set_gesture_map(tetherly_core::gesture_map::GestureMap {
            app_switch_mode: tetherly_core::gesture_map::AppSwitchMode::StickyChord,
            ..Default::default()
        })
        .expect("mode opt-in");

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
        }
        node.drive_gesture_swipe(1).expect("first swipe");
        while let Ok(_frame) = rx.try_recv() {}

        node.drive_input_button(tetherly_core::BTN_LEFT, true)
            .expect("real click");
        let alt_up = rx.recv().await.expect("Alt up before the click");
        let ev = InputEvent::from_frame(&alt_up).expect("frame");
        assert!(
            matches!(
                ev.kind,
                InputKind::Key {
                    code: 0xA4,
                    down: false,
                    ..
                }
            ),
            "real click must be preceded by the chord's Alt-up, got {:?}",
            ev.kind
        );
        let btn_down = rx.recv().await.expect("button down after commit");
        let ev = InputEvent::from_frame(&btn_down).expect("frame");
        assert!(
            matches!(ev.kind, InputKind::Button { .. }),
            "the real click follows the commit, got {:?}",
            ev.kind
        );
    }

    // Regression (win→mac reverse takeover dead): the Windows low-level mouse
    // hook reports WM_MOUSEMOVE with dx=0/dy=0 (MSLLHOOKSTRUCT carries no
    // deltas), while `maybe_auto_reverse`'s direction discipline requires an
    // into-the-edge delta (`Bottom => dy > 0`) and its boundary leniency
    // requires `dy > 0` outside the last 2px. With both fed zeros the dwell
    // resets on every boundary event and the takeover never fires — silently.
    // The hook now derives real deltas from consecutive hook positions, so a
    // sustained downward push into the bottom edge must arm, dwell, and fire
    // the polite takeover toward the topology neighbor.
    #[tokio::test]
    async fn test_auto_reverse_fires_with_zero_deltas_via_position_series() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("rev-zero-d");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rev-zero-peer");
        let peer_id = other.identity().device_id().clone();

        // Seed the peer as live so resolve_peer inside the takeover's
        // input_tunnel_attach can find it (unreachable addr is fine: the
        // attach's send fails asynchronously, but the Controller flip
        // happens before any wire I/O).
        node.shared.live.lock().unwrap().insert(
            peer_id.clone(),
            crate::runtime::trust::LivePeer {
                device_id: peer_id.clone(),
                name: "peer".into(),
                platform: "test".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: Some(45719),
                screen_port: None,
                caps: Vec::new(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
        );

        // Windows-like setup: 1920x1080, neighbor on the BOTTOM edge (win's
        // topology points down at the mac) and the node's own edge policy
        // "bottom" — exactly what the production Windows input_policy.json
        // carries. maybe_auto_reverse reads the ENGINE edge, which
        // set_input_policy mirrors.
        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);
        node.set_input_policy(crate::store::InputTunnelPolicy {
            edge: Some("bottom".into()),
            ..crate::store::InputTunnelPolicy::default()
        })
        .expect("policy set");
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .neighbors
            .insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: peer_id.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
        node.shared.peer_topologies.lock().unwrap().insert(
            peer_id.to_string(),
            TopologyStateFrame {
                device_id: peer_id.to_string(),
                display: DisplayRect::new(1920, 1080, 1.0),
                neighbors: HashMap::new(),
                config: tetherly_core::EdgeCrossingConfig::default(),
                timestamp_ms: 0,
                revision: 0,
                is_reply: false,
                edge_versions: HashMap::new(),
            },
        );

        // A live Controller tunnel session toward that peer (exactly the
        // state left behind after a mac→win forward roam: session survives
        // the peer's Leave on this side).
        let now = node.shared.clock.unix_ms();
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_rev_test".into(),
            peer_id: peer_id.to_string(),
            role: InputTunnelRole::Target,
            requested_edge: Some(DisplayEdge::Top),
            entry_x: Some(960),
            entry_y: Some(1079),
            capture_width: Some(1920),
            capture_height: Some(1080),
            started_at_ms: now,
            last_activity_ms: now,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        // Distance arming: ~1/4 screen of real traversal first (the same
        // sequence a real push produces), THEN dwell at the boundary. The
        // approach models the FIXED Windows hook: deltas derived from
        // consecutive hook positions (dy>0 while descending). The clamped
        // tail at height-1 models the OS clamp: the position stops so the
        // derived delta collapses to ZERO even though the hand keeps
        // pushing — those zero-delta boundary events must still sustain the
        // dwell via the engine-layer leniency (`dy == 0 && dwell_active`).
        // Before both fixes the hook fed hard zeros: pushing_in was always
        // false and the takeover never fired (silent, no log).
        let positions = [
            (960, 700), // far from bottom edge; arms the accumulator
            (960, 650),
            (960, 600),
            (960, 550),
            (960, 500),
            (960, 450),
            (960, 400),
            (960, 350),  // 350px total — REVERSE_ARM_MIN_PX reached
            (960, 1070), // boundary approach (not yet in the 2px gate)
            (960, 1078), // inside the y >= height-2 gate with zero delta
            (960, 1079), // OS clamp point
            (960, 1079), // clamped: position stops, hand keeps pushing
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
            (960, 1079),
        ];
        let mut prev: Option<(i32, i32)> = None;
        for (i, (x, y)) in positions.iter().enumerate() {
            let (dx, dy) = match prev {
                Some((lx, ly)) => (x - lx, y - ly),
                None => (0, 0),
            };
            prev = Some((*x, *y));
            let _ = node
                .drive_input_delta(*x, *y, dx, dy, 1920, 1080)
                .expect("reverse path must not error");
            // The dwell needs `delay_ms` (topology config; min 50 — the
            // default layout carries 100) of CONTIGUOUS boundary events.
            // Pacing the clamped tail at 12ms lets the elapsed time cross
            // 100ms while every inter-event gap stays well inside the
            // 150ms TOUCH_GAP_MS continuity window.
            if i >= 10 {
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
        }

        // The takeover must have FIRED: `last_auto_reverse` is stamped at
        // the exact moment the dwell completes, before the (network-
        // dependent) attach attempt. Watching the tunnel slot for a role
        // flip would test the network, not the bug: with an unreachable
        // test peer the attach's send_to legitimately errors, but the
        // pre-fix code never even reached this stamp because the dwell
        // reset on every zero-delta boundary event.
        let fired = std::iter::repeat_n((), 100)
            .find(|_| node.shared.last_auto_reverse.lock().unwrap().is_some())
            .is_some();
        assert!(
            fired,
            "sustained boundary push must fire the auto-reverse takeover (dwell must survive the zero-delta clamped tail)"
        );
    }

    /// Takeover demotion must immediately release the REMOTE-seat capture
    /// arming. On macOS `arm_input_capture` disassociated the hardware mouse
    /// and hid the cursor behind shields; `input_stop` used to leave that
    /// armed state in place, so a demoted controller stayed "controlling" —
    /// hidden cursor, unassociated mouse — while receiving inbound control.
    /// The capture worker only realigns armed-state on the next LOCAL
    /// physical event, which injected remote moves never produce (they pass
    /// the tap via the injected magic). Regression: after a takeover
    /// handoff, `input_stop` must drive the armed flag down right away.
    #[tokio::test]
    async fn test_input_stop_releases_remote_capture_arming() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("stop-disarm");

        // Arm state without a real hook: HookControl::set_keyboard on the
        // stub platform is a no-op, so simulate the macOS armed state the
        // runtime actually tracks: the seat flipped Remote arms capture
        // through the worker tail; here we assert the demotion contract at
        // the observable boundary — engine seat, shared seat and the armed
        // query agreeing on "local, disarmed" after input_stop.
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            engine.local_move_delta(1920, 540, 10, 0); // cross right edge -> Remote
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }
        *node.shared.input_seat.lock().unwrap() = Some(CursorSeat::Remote);

        let stopped = node.input_stop().await;
        assert!(stopped.is_ok());
        assert_eq!(
            node.input_engine_seat(),
            CursorSeat::Local,
            "engine must be forced local by input_stop"
        );
        assert_eq!(
            *node.shared.input_seat.lock().unwrap(),
            Some(CursorSeat::Local),
            "shared seat must return to local on takeover demotion"
        );
        assert!(
            !node.is_keyboard_armed(),
            "remote-seat arming must be released immediately by input_stop (no cursor-hidden/mouse-unassociated residue)"
        );
    }

    /// Deskflow MSWindowsComputer::onMouseMove alignment: while roaming the
    /// Remote seat, the capture worker must pull the physical cursor back to
    /// screen center after every consumed motion batch — the delta chain is
    /// anchored at the warp target by the echo gate, so it always measures
    /// genuine hand motion from center and never saturates at a screen
    /// boundary (the controller hand and the remote cursor own independent
    /// positions). The method returns the decision; the caller executes the
    /// warp through the echo-gated `warp_mouse_position` (whose hook-side
    /// contract is replayed in platform tests). Asserted at the decision
    /// boundary so the test never warps a real cursor.
    #[tokio::test]
    async fn test_roaming_recenter_decision_is_center_in_remote_seat() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("roam-recenter");

        // Local seat: never decide — local movement owns the whole screen.
        assert_eq!(
            node.roaming_recenter_target(1920, 1080),
            None,
            "local seat owns its edges — no recenter decision"
        );

        // Enter Remote through the Right edge (crossing event x >= width).
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            engine.local_move_delta(1920, 540, 10, 0);
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }

        // Roaming: every consumed batch decides a center pull — the target
        // is exactly the screen center and is INDEPENDENT of the hook
        // position (the decision consumes no position at all: entry-edge,
        // interior and clamped-corner states all converge to the same
        // steady-state center park).
        assert_eq!(
            node.roaming_recenter_target(1920, 1080),
            Some((960, 540)),
            "roaming batch must recenter to screen center"
        );
        assert_eq!(
            node.roaming_recenter_target(2560, 1440),
            Some((1280, 720)),
            "decision scales with the engine's screen geometry"
        );

        // After the seat returns Local, the decision must go silent again.
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.force_local();
        }
        assert_eq!(
            node.roaming_recenter_target(1920, 1080),
            None,
            "returned local seat must not recenter"
        );
    }

    /// v0.2.31 (production 2026-11-13 22:28, 8 s first entry): a pre-arm
    /// accept carries no entry placement, so the cursor on this screen is
    /// still the local user's and the zone gate must stay OPEN — a push at
    /// the shared edge right after the peer returned home must be able to
    /// arm the takeover without an interior detour. An accept WITH entry
    /// placement (a real crossing) keeps the v0.2.27 closed gate.
    #[tokio::test]
    async fn pre_arm_accept_without_entry_keeps_zone_gate_open() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("prearm-gate");
        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("prearm-gate-peer");
        let peer_id = other.identity().device_id().clone();
        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);

        node.receive_input_tunnel_request(
            &peer_id,
            InputTunnelRequestFrame {
                session_id: "tun_prearm".into(),
                client_device_id: peer_id.to_string(),
                requested_edge: None,
                entry_x: None,
                entry_y: None,
                timestamp_ms: 1,
            },
        )
        .await;
        assert_eq!(
            node.shared
                .active_input_tunnel
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.role),
            Some(InputTunnelRole::Target)
        );
        assert!(
            node.shared.reverse_zone_dirty.load(Ordering::SeqCst),
            "pre-arm accept (no entry placement) must leave the zone gate open"
        );
        assert!(
            node.input_trace_snapshot()
                .iter()
                .any(|e| e.kind == "zone_gate" && e.detail.starts_with("open: pre-arm")),
            "the gate decision must be traced"
        );

        // A real crossing accept (entry placement present) closes it again.
        node.receive_input_tunnel_request(
            &peer_id,
            InputTunnelRequestFrame {
                session_id: "tun_cross".into(),
                client_device_id: peer_id.to_string(),
                requested_edge: Some(DisplayEdge::Top),
                entry_x: Some(960),
                entry_y: Some(1079),
                timestamp_ms: 2,
            },
        )
        .await;
        assert!(
            !node.shared.reverse_zone_dirty.load(Ordering::SeqCst),
            "an accept with entry placement parks the cursor on the edge: gate closed"
        );
    }

    /// v0.2.31: the controller's applied Enter parks the cursor (gate
    /// closes, arming state restarts); its applied Leave hands the cursor
    /// back to the local user (gate re-opens).
    #[tokio::test]
    async fn controller_enter_closes_zone_gate_and_leave_reopens_it() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("gate-enter");
        node.shared.reverse_zone_dirty.store(true, Ordering::SeqCst);
        node.shared
            .reverse_move_accum_px
            .store(500, Ordering::SeqCst);

        node.note_controller_entered();
        assert!(!node.shared.reverse_zone_dirty.load(Ordering::SeqCst));
        assert_eq!(
            node.shared.reverse_move_accum_px.load(Ordering::SeqCst),
            0,
            "Enter restarts every arming state"
        );

        node.note_controller_left();
        assert!(node.shared.reverse_zone_dirty.load(Ordering::SeqCst));
        let kinds: Vec<String> = node
            .input_trace_snapshot()
            .iter()
            .filter(|e| e.kind == "zone_gate")
            .map(|e| e.detail.clone())
            .collect();
        assert_eq!(
            kinds,
            vec!["close: controller entered", "open: controller left"]
        );
    }

    /// v0.2.31 instrumentation: a Button pushed from the Remote seat is
    /// counted and traced (`push_button`) so a "left click does nothing on
    /// the mac" report can be split into controller-never-sent vs
    /// target-never-applied without RUST_LOG.
    #[tokio::test]
    async fn drive_input_button_counts_and_traces_push() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("push-button");
        node.shared
            .input_capture_active
            .store(true, std::sync::atomic::Ordering::SeqCst);
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            assert_eq!(
                engine.local_move_delta(1919, 500, 4, 0),
                Some(tetherly_core::ScreenEdge::Right)
            );
            engine.drain();
        }
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);

        let _ = node.drive_input_button(tetherly_core::BTN_LEFT, true);
        let _ = node.drive_input_button(tetherly_core::BTN_LEFT, false);
        assert_eq!(node.shared.input_tx_buttons.load(Ordering::SeqCst), 2);
        let pushes: Vec<String> = node
            .input_trace_snapshot()
            .iter()
            .filter(|e| e.kind == "push_button")
            .map(|e| e.detail.clone())
            .collect();
        assert_eq!(pushes.len(), 2);
        assert!(pushes[0].starts_with("mask=1 down=true seq="), "{pushes:?}");
        assert!(
            pushes[1].starts_with("mask=1 down=false seq="),
            "{pushes:?}"
        );

        // Local seat: nothing is pushed, nothing is counted.
        node.shared.input_engine.lock().unwrap().force_local();
        let _ = node.drive_input_button(tetherly_core::BTN_LEFT, true);
        assert_eq!(node.shared.input_tx_buttons.load(Ordering::SeqCst), 2);
    }

    /// v0.2.31: `GET /api/input` exposes the apply counters mirrored from
    /// the target pump plus the controller's button pushes.
    #[tokio::test]
    async fn input_status_report_exposes_apply_counters() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("status-ctr");
        node.shared.input_rx_applied.store(40, Ordering::SeqCst);
        node.shared.input_rx_dropped.store(2, Ordering::SeqCst);
        node.shared.input_rx_buttons.store(6, Ordering::SeqCst);
        node.shared.input_rx_wheel.store(3, Ordering::SeqCst);
        node.shared.input_rx_keys.store(9, Ordering::SeqCst);
        node.shared.input_tx_buttons.store(1, Ordering::SeqCst);

        let rep = node.input_status_report().await;
        assert_eq!(
            (
                rep.applied,
                rep.dropped,
                rep.rx_buttons,
                rep.rx_wheel,
                rep.rx_keys,
                rep.tx_buttons
            ),
            (40, 2, 6, 3, 9, 1)
        );
        let json = serde_json::to_value(&rep).unwrap();
        assert_eq!(json["applied"], 40);
        assert_eq!(json["dropped"], 2);
        // Older CLIs deserialize reports without the new fields.
        let legacy: InputStatusReport =
            serde_json::from_str(r#"{"ok":true,"channel_open":false,"seat":"local"}"#).unwrap();
        assert_eq!(legacy.applied, 0);
        assert_eq!(legacy.tx_buttons, 0);
    }

    /// Shared setup for the v0.2.33 local-owner reverse tests: a node with a
    /// live peer below its bottom edge and an accepted PRE-ARM Target
    /// session (no entry placement — the controller has not crossed, the
    /// cursor on this screen is the local user's).
    async fn local_owner_target_fixture(
        name: &str,
    ) -> (Node, std::path::PathBuf, std::path::PathBuf) {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node(name);
        let (other, dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node(&format!("{name}-peer"));
        let peer_id = other.identity().device_id().clone();
        node.shared.live.lock().unwrap().insert(
            peer_id.clone(),
            crate::runtime::trust::LivePeer {
                device_id: peer_id.clone(),
                name: "peer".into(),
                platform: "test".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: Some(45719),
                screen_port: None,
                caps: Vec::new(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
        );
        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);
        node.set_input_policy(crate::store::InputTunnelPolicy {
            edge: Some("bottom".into()),
            ..crate::store::InputTunnelPolicy::default()
        })
        .expect("policy set");
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .neighbors
            .insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: peer_id.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
        node.receive_input_tunnel_request(
            &peer_id,
            InputTunnelRequestFrame {
                session_id: "tun_prearm_local".into(),
                client_device_id: peer_id.to_string(),
                requested_edge: None,
                entry_x: None,
                entry_y: None,
                timestamp_ms: 1,
            },
        )
        .await;
        assert_eq!(
            node.active_tunnel_role(),
            Some(InputTunnelRole::Target),
            "fixture: pre-arm accept must make this node the Target"
        );
        (node, dir, dir_other)
    }

    /// v0.2.33 (production 2026-11-13 13:05:07 → 13:05:10.70, 3.6 s first
    /// entry): the peer had just returned home and re-pre-armed, so this
    /// node was Target while its own user held the cursor. A deliberate
    /// push into the shared edge took the 600 ms UN-armed dwell, which
    /// every 1px pull-back reset. With no controller on this screen, the
    /// push is the same gesture as a controller-side crossing: a fast
    /// into-edge delta must hand over at once.
    #[tokio::test]
    async fn local_owner_target_fast_push_reverses_immediately() {
        let (node, _d1, _d2) = local_owner_target_fixture("rev-local-fast").await;
        let _ = node
            .drive_input_delta(960, 1079, 0, 12, 1920, 1080)
            .expect("reverse path must not error");
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_some(),
            "a fast into-edge push while the local user owns the cursor must reverse at once"
        );
        assert!(
            node.input_trace_snapshot()
                .iter()
                .any(|e| e.kind == "reverse_fast"),
            "the fast-path decision must be traced"
        );
    }

    /// Slow / pinned variant: the cursor already rests on the clamp row, so
    /// the OS reports zero deltas while the hand pushes. The short
    /// controller-parity dwell must complete well before the 600 ms
    /// un-armed dwell would.
    #[tokio::test]
    async fn local_owner_target_pinned_push_reverses_after_short_dwell() {
        let (node, _d1, _d2) = local_owner_target_fixture("rev-local-pinned").await;
        let started = std::time::Instant::now();
        for _ in 0..40 {
            let _ = node
                .drive_input_delta(960, 1079, 0, 0, 1920, 1080)
                .expect("reverse path must not error");
            if node.shared.last_auto_reverse.lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        let fired_after = started.elapsed();
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_some(),
            "a held pinned push while the local user owns the cursor must reverse"
        );
        assert!(
            fired_after < std::time::Duration::from_millis(400),
            "the local-owner dwell must be the short controller-parity one, took {fired_after:?}"
        );
    }

    #[tokio::test]
    async fn controller_enter_restores_a_visible_cursor() {
        let (node, _d1, _d2) = local_owner_target_fixture("enter-reveal").await;
        node.note_controller_entered();
        assert!(
            node.input_trace_snapshot()
                .iter()
                .any(|e| e.kind == "cursor_reveal"),
            "a controller entering this screen must force a visible arrow cursor"
        );
    }

    /// Regression (production 2026-11-13 18:34:53, v0.2.36): the Mac was
    /// roaming Windows (cursor blanked + hidden) when the Windows takeover
    /// demoted it. The demotion released the grant without the cursor
    /// restore the edge return performs, so the Windows-driven cursor
    /// entered the Mac menu bar invisible and the user bounced back 8x.
    #[tokio::test]
    async fn demoted_roaming_controller_restores_the_cursor() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("demote-restore");
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Top);
            let crossed = engine.local_move_delta(700, 0, 0, -40);
            assert_eq!(crossed, Some(tetherly_core::ScreenEdge::Top));
            engine.drain();
        }
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_demote".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        let _ = node.input_stop().await;
        assert!(
            node.input_trace_snapshot()
                .iter()
                .any(|e| e.kind == "cursor_restore"),
            "releasing a controller grant must restore the local cursor"
        );
    }

    /// v0.2.36 (production 2026-11-13 17:52:17 → 17:56:03): while the
    /// Mac's cursor sat on this Windows Target, the user moved the
    /// Windows mouse down into the shared edge and nothing happened for
    /// minutes — no reverse log line at all. The realistic gesture is a
    /// sweep from the interior whose last pre-clamp event lands inside the
    /// promotion band (y >= height-8) but NOT on the clamp row, then one
    /// clamped event, then OS silence (LL hooks only fire on movement).
    /// That push must still hand over promptly.
    #[tokio::test]
    async fn controller_on_screen_physical_sweep_into_edge_reverses() {
        let (node, _d1, _d2) = local_owner_target_fixture("rev-sweep").await;
        node.spawn_reverse_pinned_heartbeat();
        node.note_controller_entered();
        let mut y = 600;
        while y < 1072 {
            let _ = node
                .drive_input_delta(900, y, 0, 24, 1920, 1080)
                .expect("reverse path must not error");
            y += 24;
            tokio::time::sleep(std::time::Duration::from_millis(8)).await;
        }
        let _ = node
            .drive_input_delta(900, 1074, 0, 24, 1920, 1080)
            .expect("reverse path must not error");
        tokio::time::sleep(std::time::Duration::from_millis(8)).await;
        let _ = node
            .drive_input_delta(900, 1079, 0, 5, 1920, 1080)
            .expect("reverse path must not error");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        while node.shared.last_auto_reverse.lock().unwrap().is_none()
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_some(),
            "a physical sweep into the shared edge must reverse even while the controller's cursor is on screen"
        );
    }

    /// v0.2.41 (production 2026-11-13 23:08:15 → 23:08:22, ~7 s): the Mac
    /// cursor sat on this Windows Target, the user grabbed the Windows
    /// mouse and swept ~180 px down into the shared edge. Under 300 px the
    /// push took the 600 ms un-armed dwell / pinned heartbeat, and repeat
    /// attempts hit the 3 s storm cooldown. A hand that has demonstrably
    /// moved the cursor off the controller's parked spot (interior proven +
    /// real travel) owns it: the push is the controller-parity gesture and
    /// a fast into-edge delta must hand over at once.
    #[tokio::test]
    async fn local_hand_sweep_takes_ownership_and_fast_reverses() {
        let (node, _d1, _d2) = local_owner_target_fixture("rev-hand-owns").await;
        node.note_controller_entered();
        let mut y = 900;
        while y < 1072 {
            let _ = node
                .drive_input_delta(960, y, 0, 12, 1920, 1080)
                .expect("reverse path must not error");
            y += 12;
        }
        let _ = node
            .drive_input_delta(960, 1079, 0, 12, 1920, 1080)
            .expect("reverse path must not error");
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_some(),
            "a local hand that swept the cursor into the edge must reverse on the fast push"
        );
        assert!(
            node.input_trace_snapshot()
                .iter()
                .any(|e| e.kind == "reverse_owner" && e.detail.contains("hand moved")),
            "the ownership promotion must be traced"
        );
    }

    /// Fence for the promotion above: a desk bump (a few px) after the
    /// controller entered never promotes, so a single push still waits.
    #[tokio::test]
    async fn local_hand_bump_does_not_take_ownership() {
        let (node, _d1, _d2) = local_owner_target_fixture("rev-hand-bump").await;
        node.note_controller_entered();
        let _ = node
            .drive_input_delta(960, 1040, 0, 4, 1920, 1080)
            .expect("reverse path must not error");
        let _ = node
            .drive_input_delta(960, 1046, 0, 6, 1920, 1080)
            .expect("reverse path must not error");
        let _ = node
            .drive_input_delta(960, 1079, 0, 12, 1920, 1080)
            .expect("reverse path must not error");
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_none(),
            "a bump-sized motion must not hand ownership to the local hand"
        );
    }

    /// Fence: once the controller's Enter lands (its cursor is parked on
    /// this screen) the misfire protections are back — a single fast push
    /// must NOT bounce the session. The Leave hands the cursor back to the
    /// local user and re-enables the fast path.
    #[tokio::test]
    async fn controller_on_screen_disables_fast_reverse_until_leave() {
        let (node, _d1, _d2) = local_owner_target_fixture("rev-local-fence").await;
        node.note_controller_entered();
        // Prove interior presence so only the dwell (not the zone gate)
        // stands between the push and a takeover.
        let _ = node
            .drive_input_delta(960, 400, 0, -679, 1920, 1080)
            .expect("reverse path must not error");
        node.shared.reverse_move_accum_px.store(0, Ordering::SeqCst);
        *node.shared.reverse_last_pos.lock().unwrap() = None;
        let _ = node
            .drive_input_delta(960, 1079, 0, 12, 1920, 1080)
            .expect("reverse path must not error");
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_none(),
            "with the controller on screen a single push must not reverse"
        );

        node.note_controller_left();
        let _ = node
            .drive_input_delta(960, 1079, 0, 12, 1920, 1080)
            .expect("reverse path must not error");
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_some(),
            "after the controller's Leave the local user's push must reverse at once"
        );
    }

    /// v0.2.33 (a): on Windows the center park warp ran ~6 ms BEFORE the
    /// 14-call SetSystemCursor hide, so the arrow flashed at screen center
    /// on every entry (production 13:05:10.998 warp, 13:05:11.004 hidden).
    /// With `hide_first` the hide step precedes the warp; on return with
    /// `restore_last` the cursor is moved home before it is shown again.
    #[tokio::test]
    async fn remote_seat_capture_orders_hide_and_restore_around_warps() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("cursor-order");
        node.enter_remote_seat_capture(960, 540, true);
        node.leave_remote_seat_capture(900, 1079, true);
        let kinds: Vec<String> = node
            .input_trace_snapshot()
            .iter()
            .map(|e| e.kind.clone())
            .filter(|k| {
                matches!(
                    k.as_str(),
                    "cursor_hide" | "park_warp" | "return_warp" | "cursor_restore"
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec!["cursor_hide", "park_warp", "return_warp", "cursor_restore"]
        );

        // macOS keeps its proven order: warp, then arm (dissociate + hide);
        // disarm (re-associate) then warp home.
        let (node, _dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("cursor-order-mac");
        node.enter_remote_seat_capture(960, 540, false);
        node.leave_remote_seat_capture(900, 1079, false);
        let kinds: Vec<String> = node
            .input_trace_snapshot()
            .iter()
            .map(|e| e.kind.clone())
            .filter(|k| {
                matches!(
                    k.as_str(),
                    "cursor_hide" | "park_warp" | "return_warp" | "cursor_restore"
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec!["park_warp", "cursor_hide", "cursor_restore", "return_warp"]
        );
    }

    /// v0.2.48 (production 2026-11-14 14:15:04.760 crossing → 04.768
    /// restored): on the Windows edge return the grant release ran first,
    /// and its disarm restored the system cursors (SPI_SETCURSORS, 8-14 ms)
    /// while the physical cursor was still parked at screen center — the
    /// arrow flashed there before the return warp: the "Windows return
    /// hitch". The return warp must precede every cursor restore and the
    /// release.
    #[tokio::test]
    async fn edge_return_warps_home_before_grant_release_restores_cursor() {
        let (node, _dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("return-warp-first");
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_ctl".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: Some(tetherly_core::DisplayEdge::Bottom),
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        node.end_remote_roaming_stint(743, 1031, true, true);
        let kinds: Vec<String> = node
            .input_trace_snapshot()
            .iter()
            .map(|e| e.kind.clone())
            .filter(|k| matches!(k.as_str(), "return_warp" | "cursor_restore" | "release"))
            .collect();
        assert_eq!(
            kinds.first().map(String::as_str),
            Some("return_warp"),
            "the cursor must be home before anything shows it again: {kinds:?}"
        );
        assert!(
            kinds.iter().any(|k| k == "release"),
            "grant released: {kinds:?}"
        );
        assert!(node.active_tunnel_role().is_none());
    }

    /// v0.2.49 review: a release from a DIFFERENT peer for a DIFFERENT
    /// session must not wipe the live grant. The old code `take()`-ed the
    /// slot before checking, silently clearing it with no seat event, UI
    /// event or audit row.
    #[tokio::test]
    async fn foreign_tunnel_release_keeps_the_live_grant() {
        let (node, _dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("foreign-release");
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_live".to_string(),
            peer_id: "tdev_aaaaaaaaaaaaaaaa".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        let stranger = DeviceId::parse("tdev_bbbbbbbbbbbbbbbb").unwrap();
        node.receive_input_tunnel_release(
            &stranger,
            InputTunnelReleaseFrame {
                session_id: "tun_old".to_string(),
                exit_edge: None,
                return_x: None,
                return_y: None,
                reason: "stale".to_string(),
                timestamp_ms: 0,
            },
        )
        .await;
        assert_eq!(
            node.active_tunnel_role(),
            Some(InputTunnelRole::Controller),
            "a foreign release must leave the live grant in place"
        );
    }

    /// §187: session_id alone must not authorize a release. The controller
    /// mints `tun_<now_ms>` — guessable — so a third authenticated peer that
    /// forges a release with the LIVE session id must not tear down the
    /// grant that belongs to another peer. (v0.2.49 covered the
    /// stranger+different-id arm; this pins the stranger+same-id arm.)
    #[tokio::test]
    async fn foreign_release_with_guessed_session_id_keeps_the_live_grant() {
        let (node, _dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("foreign-release-same-id");
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_1700000000000".to_string(),
            peer_id: "tdev_aaaaaaaaaaaaaaaa".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        let stranger = DeviceId::parse("tdev_bbbbbbbbbbbbbbbb").unwrap();
        node.receive_input_tunnel_release(
            &stranger,
            InputTunnelReleaseFrame {
                session_id: "tun_1700000000000".to_string(),
                exit_edge: None,
                return_x: None,
                return_y: None,
                reason: "forged".to_string(),
                timestamp_ms: 0,
            },
        )
        .await;
        assert_eq!(
            node.active_tunnel_role(),
            Some(InputTunnelRole::Controller),
            "a foreign release must not kill the grant even with the live session id"
        );
    }

    /// §187: same pin on the resp arm — a forged ACCEPTED resp with the live
    /// session id must not commit capture size or drive the accept chain
    /// toward the forger's own channel.
    #[tokio::test]
    async fn foreign_resp_with_guessed_session_id_is_dropped() {
        let (node, _dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "foreign-resp-same-id",
                10_000,
            );
        node.shared
            .input_capture_active
            .store(true, Ordering::SeqCst);
        let peer = DeviceId::from_id_pk(&[44u8; 32]);
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_10000".to_string(),
            peer_id: peer.to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: clock.unix_ms(),
            last_activity_ms: clock.unix_ms(),
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        let stranger = DeviceId::parse("tdev_bbbbbbbbbbbbbbbb").unwrap();
        node.receive_input_tunnel_resp(
            &stranger,
            InputTunnelRespFrame {
                session_id: "tun_10000".to_string(),
                accepted: true,
                reject_reason: None,
                capture_width: Some(1234),
                capture_height: Some(567),
                timestamp_ms: clock.unix_ms(),
            },
        )
        .await;
        let session = node.shared.active_input_tunnel.lock().unwrap();
        assert!(
            session.as_ref().is_some_and(|s| s.capture_width.is_none()),
            "a foreign resp must not commit capture size onto the live grant"
        );
    }

    /// §187: same pin on the ADR-138 remote-session Close — the OR match let
    /// any peer in through one arm alone, and `rs_<now_ms>` is guessable.
    #[tokio::test]
    async fn foreign_remote_session_close_with_guessed_id_keeps_the_session() {
        let (node, _dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("foreign-rs-close");
        let peer = DeviceId::from_id_pk(&[44u8; 32]);
        let mut sm = RemoteSessionStateMachine::new();
        let _ = sm.request_received();
        let _ = sm.accepted();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_10000".to_string(),
                peer_id: peer.to_string(),
                role: InputTunnelRole::SessionTarget,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 0,
                last_activity_ms: 0,
            },
            machine: sm,
            embedded: false,
        });
        let stranger = DeviceId::parse("tdev_bbbbbbbbbbbbbbbb").unwrap();
        node.receive_remote_session_close(
            &stranger,
            RemoteSessionCloseFrame {
                session_id: "rs_10000".to_string(),
                reason: "forged".into(),
                timestamp_ms: 0,
            },
        )
        .await;
        assert!(
            node.shared.remote_session.lock().unwrap().is_some(),
            "a foreign close must not tear down the live session"
        );
    }

    /// v0.2.48: the watcher reconcile rescues a stranded Remote seat whose
    /// Controller grant outlived its channel with `release_grant = true`.
    /// `rescue_seat_to_local` held the engine lock across the release,
    /// whose `set_remote_screen(None)` relocks the engine — a same-thread
    /// std Mutex relock that froze the watcher (and every input path
    /// behind the engine lock). It must also warp home before the release
    /// restores the cursor, as the edge return does.
    /// v0.2.49 review: `drive_gesture_swipe` took `input_engine` and then
    /// `active_input_tunnel`, while `input_tunnel_status` (1s watcher, HTTP
    /// status) takes them in the opposite order — an ABBA deadlock that
    /// freezes the hook thread. The swipe path must read the tunnel slot
    /// BEFORE it locks the engine, so a thread parked on the tunnel lock
    /// never holds the engine.
    #[test]
    fn gesture_swipe_never_holds_engine_while_waiting_for_tunnel_lock() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("swipe-order");
        let tunnel_guard = node.shared.active_input_tunnel.lock().unwrap();
        let worker = node.clone_handle();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(worker.drive_gesture_swipe(1).is_ok());
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        let engine_free = node.shared.input_engine.try_lock().is_ok();
        drop(tunnel_guard);
        let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert!(
            engine_free,
            "swipe must not hold input_engine while blocked on active_input_tunnel"
        );
    }

    #[tokio::test]
    async fn reconcile_rescue_with_stale_controller_grant_releases_without_deadlock() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("rescue-release");
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_ctl".to_string(),
            peer_id: "tdev_peer".to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: Some(tetherly_core::DisplayEdge::Bottom),
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 0,
            last_activity_ms: 0,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(1920, 540, 10, 0);
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }
        let worker = node.clone_handle();
        let (tx, rx) = std::sync::mpsc::channel();
        // A plain thread: on a deadlock it is leaked, the test still fails.
        std::thread::spawn(move || {
            let _ = tx.send(worker.reconcile_stranded_remote_seat());
        });
        let rescued = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("reconcile rescue must not deadlock on the engine lock");
        assert!(rescued);
        assert!(node.active_tunnel_role().is_none(), "stale grant released");
        let kinds: Vec<String> = node
            .input_trace_snapshot()
            .iter()
            .map(|e| e.kind.clone())
            .filter(|k| matches!(k.as_str(), "return_warp" | "cursor_restore" | "release"))
            .collect();
        let pos = |k: &str| kinds.iter().position(|x| x == k);
        assert!(
            pos("return_warp").is_some() && pos("return_warp") < pos("release"),
            "the cursor goes home before the release: {kinds:?}"
        );
    }

    /// v0.2.34 (production 2026-11-13 16:01:49.6 → 16:01:51.14): the
    /// controller left this Target through the shared edge and its cursor
    /// stayed parked ON that edge — a visible leftover pointer, and a
    /// pinned clamp-band position from which one stray zero-delta touch
    /// let the local-owner short dwell steal the controller role (the
    /// peer was then a Target and its next crossing needed a slow reverse).
    /// The Leave must park the cursor off the edge and clear the pinned
    /// anchor; a deliberate push to the edge must still hand over at once.
    #[tokio::test]
    async fn controller_leave_parks_target_cursor_off_the_shared_edge() {
        let (node, _d1, _d2) = local_owner_target_fixture("rev-leave-park").await;
        node.note_controller_entered();
        // The controller's last moves pinned the cursor on the shared edge.
        let _ = node
            .drive_input_delta(960, 1079, 0, 0, 1920, 1080)
            .expect("reverse path must not error");
        node.note_controller_left();
        let parked = node.park_target_cursor_after_leave(true, (1920, 1080));
        assert_eq!(parked, Some((960, 540)), "leave parks at screen center");
        assert!(
            node.shared.reverse_pinned_touch.lock().unwrap().is_none(),
            "the leave park must drop any pinned-edge anchor"
        );
        assert!(
            node.input_trace_snapshot()
                .iter()
                .any(|e| e.kind == "target_park"),
            "the leave park must be traced"
        );
        for _ in 0..25 {
            let _ = node
                .drive_input_delta(960, 540, 0, 0, 1920, 1080)
                .expect("reverse path must not error");
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_none(),
            "stray zero-delta events at the parked point must never reverse"
        );
        let _ = node
            .drive_input_delta(960, 1079, 0, 12, 1920, 1080)
            .expect("reverse path must not error");
        assert!(
            node.shared.last_auto_reverse.lock().unwrap().is_some(),
            "a deliberate push to the edge after the park must still reverse at once"
        );
    }

    /// Platforms without the leave park (flag off) keep the cursor where
    /// the controller left it and emit no park trace.
    #[tokio::test]
    async fn controller_leave_park_disabled_is_a_no_op() {
        let (node, _d1, _d2) = local_owner_target_fixture("rev-leave-nopark").await;
        node.note_controller_left();
        assert_eq!(
            node.park_target_cursor_after_leave(false, (1920, 1080)),
            None
        );
        assert!(!node
            .input_trace_snapshot()
            .iter()
            .any(|e| e.kind == "target_park"));
    }
}

#[cfg(test)]
mod remote_screen_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// v0.2.32: the tunnel ACCEPT already carries the target's screen size
    /// (`capture_width/height`); the controller must feed it into the engine
    /// so remote deltas normalize 1:1 against the PEER screen, and the
    /// grant's end must clear it (the next peer may differ). The persisted
    /// `remote_speed_percent` is mirrored into the engine on the drive
    /// path like the other edge-crossing knobs.
    #[tokio::test]
    async fn tunnel_accept_feeds_peer_screen_into_engine_and_release_clears_it() {
        let (node, _dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "peer-screen",
                10_000,
            );
        node.shared
            .input_capture_active
            .store(true, Ordering::SeqCst);
        let peer = DeviceId::from_id_pk(&[44u8; 32]);

        // Pre-armed controller grant (the attach path) and a live outbound
        // channel so the accept path never dials.
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_screen".to_string(),
            peer_id: peer.to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: None,
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: clock.unix_ms(),
            last_activity_ms: clock.unix_ms(),
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        let (tx, _rx) = tokio::sync::mpsc::channel::<tetherly_core::InnerFrame>(64);
        *node.shared.input_out.lock().unwrap() = Some((0, tx));

        node.receive_input_tunnel_resp(
            &peer,
            InputTunnelRespFrame {
                session_id: "tun_screen".to_string(),
                accepted: true,
                reject_reason: None,
                capture_width: Some(1470),
                capture_height: Some(956),
                timestamp_ms: clock.unix_ms(),
            },
        )
        .await;
        assert_eq!(
            node.shared.input_engine.lock().unwrap().remote_screen(),
            Some((1470, 956)),
            "accept must hand the peer screen to the engine"
        );

        node.topology_update_config(
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(150),
            None,
        )
        .await
        .unwrap();
        // An interior local move runs the config mirror without crossing.
        assert_eq!(
            node.drive_input_delta(100, 100, 1, 0, 1920, 1080).unwrap(),
            None
        );
        assert_eq!(
            node.shared
                .input_engine
                .lock()
                .unwrap()
                .remote_speed_percent(),
            150,
            "drive path must mirror remote_speed_percent into the engine"
        );

        node.release_input_tunnel_local("test");
        assert_eq!(
            node.shared.input_engine.lock().unwrap().remote_screen(),
            None,
            "the grant's end must forget the peer screen"
        );
    }
}

#[cfg(test)]
mod attach_channel_tests {
    use super::*;
    use tetherly_core::{TrustStore, TrustedPeer};

    /// v0.2.32: `input_tunnel_attach` must drop the previous outbound input
    /// channel BEFORE the request hits the wire. Production (v0.2.31 trace):
    /// the peer's ACCEPT resp was processed while attach was still inside
    /// `send_to`, so the resp dialed channel gen N, attach then nulled
    /// `input_out` and the next drive dialed gen N+1 — two dials per
    /// takeover and the first Mac entry stalled on the dead gen N. Modelled
    /// with a peer whose `send_to` fails: the stale channel installed before
    /// attach must be gone even though the request never left, which only
    /// holds when the drop precedes the send.
    #[tokio::test]
    async fn attach_drops_stale_outbound_channel_before_the_request_hits_the_wire() {
        use crate::runtime::clipboard_policy_tests::temp_test_node;

        let (node, _dir) = temp_test_node("attach_channel_drop");
        let peer = DeviceId::from_id_pk(&[77u8; 32]);
        node.shared
            .trust
            .lock()
            .expect("trust")
            .put(TrustedPeer {
                device_id: peer.clone(),
                id_pk: [77u8; 32],
                n_pk: [78u8; 32],
                alias: "unreachable".into(),
                paired_at: 1,
                revoked: false,
            })
            .expect("seed trust");

        let (tx, _rx) = tokio::sync::mpsc::channel::<tetherly_core::InnerFrame>(4);
        *node.shared.input_out.lock().unwrap() = Some((41, tx));

        let err = node
            .input_tunnel_attach(&peer.to_string(), Some(DisplayEdge::Bottom), None, None)
            .await
            .expect_err("peer has no session: send must fail");
        assert!(
            err.to_string().contains("not connected"),
            "unexpected failure: {err}"
        );
        assert!(
            node.shared.input_out.lock().unwrap().is_none(),
            "stale outbound channel must be dropped before send_to, not after"
        );
    }

    /// v0.2.47: fine Move frames go only to peers advertising the fine
    /// input grid; this node itself advertises it in every caps report.
    #[tokio::test]
    async fn fine_input_grid_is_advertised_and_gated_on_peer_caps() {
        let (node, _dir) = crate::runtime::clipboard_policy_tests::temp_test_node("fine-units");
        let cap = tetherly_core::input_units_cap();
        assert!(
            node.local_caps_report().caps.contains(&cap),
            "local caps must advertise {cap}"
        );

        let (other, _dir_other) =
            crate::runtime::clipboard_policy_tests::temp_test_node("fine-units-peer");
        let peer_id = other.identity().device_id().clone();
        assert!(
            !node.peer_supports_fine_input(&peer_id),
            "unknown peer must get legacy frames"
        );
        let live = |caps: Vec<String>| crate::runtime::trust::LivePeer {
            device_id: peer_id.clone(),
            name: "peer".into(),
            platform: "test".into(),
            addr: "127.0.0.1:1".parse().unwrap(),
            handshake_hash: [0u8; 32],
            file_port: None,
            input_port: Some(45719),
            screen_port: None,
            caps,
            path: tetherly_core::PathKind::Lan,
            rtt_ms: None,
            last_seen_ms: 0,
        };
        node.shared
            .live
            .lock()
            .unwrap()
            .insert(peer_id.clone(), live(vec!["inputport=45719".into()]));
        assert!(
            !node.peer_supports_fine_input(&peer_id),
            "peer without the cap (pre-v0.2.47) must get legacy frames"
        );
        node.shared
            .live
            .lock()
            .unwrap()
            .insert(peer_id.clone(), live(vec![cap.clone()]));
        assert!(node.peer_supports_fine_input(&peer_id));
    }
}

#[cfg(test)]
mod multi_peer_coexistence_tests {
    use super::*;
    use tetherly_core::EdgeNeighbor;

    fn dummy_live_peer(id: &DeviceId) -> crate::runtime::trust::LivePeer {
        crate::runtime::trust::LivePeer {
            device_id: id.clone(),
            name: "peer".into(),
            platform: "windows".into(),
            addr: "127.0.0.1:45717".parse().unwrap(),
            handshake_hash: [0u8; 32],
            file_port: Some(45718),
            input_port: Some(45719),
            screen_port: Some(45720),
            caps: Vec::new(),
            path: tetherly_core::PathKind::Lan,
            rtt_ms: Some(1),
            last_seen_ms: 1000,
        }
    }

    fn ephemeral_cfg(name: &str) -> (NodeConfig, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-3node-{name}-{}-{}",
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
    async fn three_node_idle_input_channels_coexist_without_aborting_each_other() {
        let (hub_cfg, d_hub) = ephemeral_cfg("hub-win");
        let hub = Node::start(hub_cfg).unwrap();
        let hub_run = hub.clone_handle();
        tokio::spawn(async move {
            let _ = hub_run.run().await;
        });

        let (p1_cfg, d_p1) = ephemeral_cfg("mac-peer");
        let p1 = Node::start(p1_cfg).unwrap();
        let p1_run = p1.clone_handle();
        tokio::spawn(async move {
            let _ = p1_run.run().await;
        });

        let (p2_cfg, d_p2) = ephemeral_cfg("laptop-peer");
        let p2 = Node::start(p2_cfg).unwrap();
        let p2_run = p2.clone_handle();
        tokio::spawn(async move {
            let _ = p2_run.run().await;
        });

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while (hub.control_port() == 0 || hub.input_port() == 0)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_ne!(hub.control_port(), 0);
        assert_ne!(hub.input_port(), 0);

        let pin1 = [1, 2, 3, 4, 5, 6, 7, 8];
        hub.set_pin(pin1);
        p1.set_pin(pin1);
        p1.dial(hub.control_addr()).await.unwrap();

        let pin2 = [8, 7, 6, 5, 4, 3, 2, 1];
        hub.set_pin(pin2);
        p2.set_pin(pin2);
        p2.dial(hub.control_addr()).await.unwrap();

        let hub_id = hub.identity().device_id().clone();
        let p1_id = p1.identity().device_id().clone();
        let p2_id = p2.identity().device_id().clone();

        // Wait until CapsUpdate populates hub's input_port on both peers.
        let cap_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < cap_deadline {
            let ok1 = p1
                .shared
                .live
                .lock()
                .unwrap()
                .get(&hub_id)
                .and_then(|l| l.input_port)
                .is_some();
            let ok2 = p2
                .shared
                .live
                .lock()
                .unwrap()
                .get(&hub_id)
                .and_then(|l| l.input_port)
                .is_some();
            if ok1 && ok2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }

        p1.open_input(&hub_id).await.unwrap();
        p2.open_input(&hub_id).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        assert_eq!(
            hub.shared.input_client_task.lock().unwrap().len(),
            2,
            "both inbound 45719 client tasks must coexist without aborting each other"
        );
        assert!(p1.input_channel_open_sync());
        assert!(p2.input_channel_open_sync());

        // Probing p1 again must keep p1 AND p2 alive.
        p1.open_input(&hub_id).await.unwrap();
        p2.open_input(&hub_id).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(hub.shared.input_client_task.lock().unwrap().len(), 2);

        // Now p2 pre-arms and crosses into hub; a background idle pre-arm and
        // ClipHint probe from p1 must NOT hijack hub's active Remote seat.
        p2.input_tunnel_attach(&hub_id.to_string(), Some(DisplayEdge::Left), None, None)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        p2.send_input_events(
            vec![
                InputEvent::enter(1),
                InputEvent::move_to(
                    2,
                    tetherly_core::SCREEN_UNITS / 2,
                    tetherly_core::SCREEN_UNITS / 2,
                ),
            ],
            "test_p2_roam",
        )
        .unwrap();
        let roam_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while hub.input_seat() != Some(CursorSeat::Remote)
            && tokio::time::Instant::now() < roam_deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(hub.input_seat(), Some(CursorSeat::Remote));
        assert_eq!(*hub.shared.input_peer.lock().unwrap(), Some(p2_id.clone()));

        // Background idle pre-arm + ClipHint probe from p1 while p2 is roaming:
        hub.receive_input_tunnel_request(
            &p1_id,
            InputTunnelRequestFrame {
                session_id: "tun_idle_p1".into(),
                client_device_id: p1_id.to_string(),
                requested_edge: Some(DisplayEdge::Top),
                entry_x: None,
                entry_y: None,
                timestamp_ms: tetherly_core::now_ms(),
            },
        )
        .await;
        p1.open_input(&hub_id).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;

        assert_eq!(
            hub.input_seat(),
            Some(CursorSeat::Remote),
            "idle ClipHint probe from 3rd node must not clobber Remote seat"
        );
        assert_eq!(
            *hub.shared.input_peer.lock().unwrap(),
            Some(p2_id.clone()),
            "idle pre-arm from 3rd node must not steal input_peer from active controller"
        );
        assert_eq!(
            hub.shared
                .active_input_tunnel
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.peer_id.as_str()),
            Some(p2_id.as_str()),
            "active Target tunnel must stay bound to p2 during p1's idle pre-arm"
        );

        hub.shutdown();
        p1.shutdown();
        p2.shutdown();
        let _ = std::fs::remove_dir_all(d_hub);
        let _ = std::fs::remove_dir_all(d_p1);
        let _ = std::fs::remove_dir_all(d_p2);
    }

    #[tokio::test]
    async fn three_node_idle_pre_arms_do_not_ping_pong_or_supersede() {
        let (hub_cfg, d_hub) = ephemeral_cfg("hub-win");
        let hub = Node::start(hub_cfg).unwrap();
        let hub_run = hub.clone_handle();
        tokio::spawn(async move {
            let _ = hub_run.run().await;
        });

        let (p1_cfg, d_p1) = ephemeral_cfg("mac-peer");
        let p1 = Node::start(p1_cfg).unwrap();
        let p1_run = p1.clone_handle();
        tokio::spawn(async move {
            let _ = p1_run.run().await;
        });

        let (p2_cfg, d_p2) = ephemeral_cfg("laptop-peer");
        let p2 = Node::start(p2_cfg).unwrap();
        let p2_run = p2.clone_handle();
        tokio::spawn(async move {
            let _ = p2_run.run().await;
        });

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while (hub.control_port() == 0 || hub.input_port() == 0)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let pin1 = [1, 2, 3, 4, 5, 6, 7, 8];
        hub.set_pin(pin1);
        p1.set_pin(pin1);
        p1.dial(hub.control_addr()).await.unwrap();

        let pin2 = [8, 7, 6, 5, 4, 3, 2, 1];
        hub.set_pin(pin2);
        p2.set_pin(pin2);
        p2.dial(hub.control_addr()).await.unwrap();

        let p1_id = p1.identity().device_id().clone();
        let p2_id = p2.identity().device_id().clone();

        // Both peers are idle (hub is in Local seat); p2 pre-arms first.
        hub.receive_input_tunnel_request(
            &p2_id,
            InputTunnelRequestFrame {
                session_id: "tun_prearm_p2".into(),
                client_device_id: p2_id.to_string(),
                requested_edge: Some(DisplayEdge::Left),
                entry_x: None,
                entry_y: None,
                timestamp_ms: tetherly_core::now_ms(),
            },
        )
        .await;
        assert_eq!(
            hub.shared
                .active_input_tunnel
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.peer_id.as_str()),
            Some(p2_id.as_str())
        );

        // Background idle pre-arm from p1 while hub is still Local must NOT
        // supersede p2's existing Target pre-arm or churn active_input_tunnel.
        hub.receive_input_tunnel_request(
            &p1_id,
            InputTunnelRequestFrame {
                session_id: "tun_prearm_p1".into(),
                client_device_id: p1_id.to_string(),
                requested_edge: Some(DisplayEdge::Top),
                entry_x: None,
                entry_y: None,
                timestamp_ms: tetherly_core::now_ms(),
            },
        )
        .await;
        assert_eq!(
            hub.shared
                .active_input_tunnel
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.peer_id.as_str()),
            Some(p2_id.as_str()),
            "idle pre-arm from p1 while Local must not supersede p2's Target pre-arm"
        );

        // Active crossing request (with entry coordinates) from p1 DOES take over.
        hub.receive_input_tunnel_request(
            &p1_id,
            InputTunnelRequestFrame {
                session_id: "tun_cross_p1".into(),
                client_device_id: p1_id.to_string(),
                requested_edge: Some(DisplayEdge::Top),
                entry_x: Some(500),
                entry_y: Some(0),
                timestamp_ms: tetherly_core::now_ms(),
            },
        )
        .await;
        assert_eq!(
            hub.shared
                .active_input_tunnel
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.peer_id.as_str()),
            Some(p1_id.as_str()),
            "active edge crossing with entry coords must still take over"
        );

        hub.shutdown();
        p1.shutdown();
        p2.shutdown();
        let _ = std::fs::remove_dir_all(d_hub);
        let _ = std::fs::remove_dir_all(d_p1);
        let _ = std::fs::remove_dir_all(d_p2);
    }

    #[test]
    fn inset_target_cursor_after_leave_converts_screen_units_to_pixels() {
        let (hub, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("leave-inset-hub");
        hub.shared
            .input_engine
            .lock()
            .unwrap()
            .set_edge(tetherly_core::ScreenEdge::Right);

        // sx=3000 on 1920px wide screen is ~576px (not near right edge 1904px);
        // without SCREEN_UNITS->px conversion, 3000 >= 1904 falsely insetted!
        hub.shared.input_sink.lock().unwrap().cursor = (3000, 5000);
        assert_eq!(hub.inset_target_cursor_after_leave((1920, 1080)), None);

        // sx=9990 on 1920px is ~1917px >= 1904px -> insets to (1903, 540) and
        // stores back SCREEN_UNITS (~9917), not raw pixels (1903).
        hub.shared.input_sink.lock().unwrap().cursor = (9990, 5000);
        assert_eq!(
            hub.inset_target_cursor_after_leave((1920, 1080)),
            Some((1903, 540))
        );
        let stored = hub.shared.input_sink.lock().unwrap().cursor;
        assert!(
            stored.0 > 9000 && stored.0 < 10_000,
            "stored x must be in SCREEN_UNITS, got {stored:?}"
        );

        hub.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn multi_neighbor_approaching_edge_switches_preferred_roam_target() {
        let (hub, _dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("multi-neighbor-hub");
        let right_peer = DeviceId::from_id_pk(&[61u8; 32]);
        let bottom_peer = DeviceId::from_id_pk(&[62u8; 32]);
        {
            let mut live = hub.shared.live.lock().unwrap();
            live.insert(right_peer.clone(), dummy_live_peer(&right_peer));
            live.insert(bottom_peer.clone(), dummy_live_peer(&bottom_peer));
        }
        {
            let mut layout = hub.shared.topology_layout.lock().unwrap();
            layout.neighbors.insert(
                DisplayEdge::Right,
                EdgeNeighbor {
                    peer_id: right_peer.to_string(),
                    peer_edge: DisplayEdge::Left,
                    offset: 0,
                },
            );
            layout.neighbors.insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: bottom_peer.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
        }

        assert_eq!(
            hub.approaching_topology_neighbor(1918, 540, 4, 0, 1920, 1080),
            Some((DisplayEdge::Right, right_peer.clone()))
        );
        assert_eq!(
            hub.approaching_topology_neighbor(960, 1078, 0, 4, 1920, 1080),
            Some((DisplayEdge::Bottom, bottom_peer.clone()))
        );
        *hub.shared.preferred_roam_target.lock().unwrap() =
            Some((DisplayEdge::Bottom, bottom_peer.clone()));
        assert_eq!(
            hub.configured_roaming_target(),
            Some((bottom_peer, Some(DisplayEdge::Bottom)))
        );
    }

    #[tokio::test]
    async fn three_node_multi_hop_roaming_switches_peer_and_returns_through_hub() {
        let (hub_cfg, d_hub) = ephemeral_cfg("hop-hub");
        let hub = Node::start(hub_cfg).unwrap();
        let hub_run = hub.clone_handle();
        tokio::spawn(async move {
            let _ = hub_run.run().await;
        });

        let (mac_cfg, d_mac) = ephemeral_cfg("hop-mac");
        let mac = Node::start(mac_cfg).unwrap();
        let mac_run = mac.clone_handle();
        tokio::spawn(async move {
            let _ = mac_run.run().await;
        });

        let (lap_cfg, d_lap) = ephemeral_cfg("hop-lap");
        let lap = Node::start(lap_cfg).unwrap();
        let lap_run = lap.clone_handle();
        tokio::spawn(async move {
            let _ = lap_run.run().await;
        });

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while (hub.control_port() == 0 || mac.control_port() == 0 || lap.control_port() == 0)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // Full 3-clique pairing so mac <-> hub <-> lap all have direct Noise channels.
        let p1 = [1, 1, 1, 1, 1, 1, 1, 1];
        hub.set_pin(p1);
        mac.set_pin(p1);
        mac.dial(hub.control_addr()).await.unwrap();

        let p2 = [2, 2, 2, 2, 2, 2, 2, 2];
        hub.set_pin(p2);
        lap.set_pin(p2);
        lap.dial(hub.control_addr()).await.unwrap();

        let p3 = [3, 3, 3, 3, 3, 3, 3, 3];
        lap.set_pin(p3);
        mac.set_pin(p3);
        mac.dial(lap.control_addr()).await.unwrap();

        let hub_id = hub.identity().device_id().clone();
        let mac_id = mac.identity().device_id().clone();
        let lap_id = lap.identity().device_id().clone();

        // Wait for live sessions + input ports.
        let cap_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < cap_deadline {
            let ready = {
                let ml = mac.shared.live.lock().unwrap();
                ml.get(&hub_id).and_then(|l| l.input_port).is_some()
                    && ml.get(&lap_id).and_then(|l| l.input_port).is_some()
            };
            if ready {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }

        // Configure physical topology: Mac(Top) <-> Hub(Bottom), Hub(Right) <-> Lap(Left).
        {
            let mut l = mac.shared.topology_layout.lock().unwrap();
            l.display = DisplayRect::new(1470, 956, 2.0);
            l.display_manual = true;
            l.neighbors.insert(
                DisplayEdge::Top,
                EdgeNeighbor {
                    peer_id: hub_id.to_string(),
                    peer_edge: DisplayEdge::Bottom,
                    offset: 0,
                },
            );
        }
        {
            let mut l = hub.shared.topology_layout.lock().unwrap();
            l.display = DisplayRect::new(1920, 1080, 1.0);
            l.display_manual = true;
            l.neighbors.insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: mac_id.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
            l.neighbors.insert(
                DisplayEdge::Right,
                EdgeNeighbor {
                    peer_id: lap_id.to_string(),
                    peer_edge: DisplayEdge::Left,
                    offset: 0,
                },
            );
        }
        {
            let mut l = lap.shared.topology_layout.lock().unwrap();
            l.display = DisplayRect::new(2560, 1600, 1.5);
            l.display_manual = true;
            l.neighbors.insert(
                DisplayEdge::Left,
                EdgeNeighbor {
                    peer_id: hub_id.to_string(),
                    peer_edge: DisplayEdge::Right,
                    offset: 0,
                },
            );
        }
        let _ = mac.topology_broadcast_state().await;
        let _ = hub.topology_broadcast_state().await;
        let _ = lap.topology_broadcast_state().await;
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        // Pre-arm Mac -> Hub on Mac and drive across Top -> Hub -> Right -> Lap!
        mac.shared
            .input_capture_active
            .store(true, std::sync::atomic::Ordering::SeqCst);
        mac.input_tunnel_attach(&hub_id.to_string(), Some(DisplayEdge::Top), None, None)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;

        assert_eq!(
            mac.drive_input_delta(735, 0, 0, -10, 1470, 956).unwrap(),
            Some(ScreenEdge::Top)
        );
        let d1 = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while hub.input_seat() != Some(CursorSeat::Remote) && tokio::time::Instant::now() < d1 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(hub.input_seat(), Some(CursorSeat::Remote));

        // Sweep across Hub to Right edge -> hops directly onto Lap while Hub returns Local!
        mac.drive_input_delta(735, 478, 960, -400, 1470, 956)
            .unwrap();
        assert_eq!(
            mac.drive_input_delta(735, 478, 20, 0, 1470, 956).unwrap(),
            Some(ScreenEdge::Right)
        );
        let d2 = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while (lap.input_seat() != Some(CursorSeat::Remote)
            || hub.input_seat() == Some(CursorSeat::Remote))
            && tokio::time::Instant::now() < d2
        {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert_eq!(mac.input_engine_seat(), CursorSeat::Remote);
        assert_eq!(*mac.shared.input_peer.lock().unwrap(), Some(lap_id.clone()));
        assert_eq!(lap.input_seat(), Some(CursorSeat::Remote));
        assert_eq!(hub.input_seat(), Some(CursorSeat::Local));
        assert_eq!(lap.shared.input_rx_dropped.load(Ordering::SeqCst), 0);

        mac.shutdown();
        hub.shutdown();
        lap.shutdown();
        let _ = std::fs::remove_dir_all(d_mac);
        let _ = std::fs::remove_dir_all(d_hub);
        let _ = std::fs::remove_dir_all(d_lap);
    }

    #[tokio::test]
    async fn detached_drag_probe_survives_immediate_45719_reconnect_abort() {
        let (hub_cfg, d_hub) = ephemeral_cfg("probe-hub");
        let hub = Node::start(hub_cfg).unwrap();
        let hub_run = hub.clone_handle();
        tokio::spawn(async move {
            let _ = hub_run.run().await;
        });

        let (ctrl_cfg, d_ctrl) = ephemeral_cfg("probe-ctrl");
        let ctrl = Node::start(ctrl_cfg).unwrap();
        let ctrl_run = ctrl.clone_handle();
        tokio::spawn(async move {
            let _ = ctrl_run.run().await;
        });

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while (hub.control_port() == 0 || hub.input_port() == 0)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let pin = [4, 4, 4, 4, 4, 4, 4, 4];
        hub.set_pin(pin);
        ctrl.set_pin(pin);
        ctrl.dial(hub.control_addr()).await.unwrap();
        let hub_id = hub.identity().device_id().clone();

        let cap_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < cap_deadline {
            if ctrl
                .shared
                .live
                .lock()
                .unwrap()
                .get(&hub_id)
                .and_then(|l| l.input_port)
                .is_some()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }

        // Send Enter, Move, BTN_LEFT down, Leave on channel 1, then immediately
        // reconnect channel 2 from ctrl (which aborts old `input_client_task`).
        ctrl.open_input(&hub_id).await.unwrap();
        ctrl.send_input_events(
            vec![
                InputEvent::enter(1),
                InputEvent::move_to(2, 5000, 5000),
                InputEvent::button(3, tetherly_core::BTN_LEFT, true),
                InputEvent::leave(4),
            ],
            "test_leave_drag",
        )
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        // Simulate controller ghost-roam guard re-pre-arming by tearing & re-dialing 45719!
        *ctrl.shared.input_out.lock().unwrap() = None;
        *ctrl.shared.input_out_peer.lock().unwrap() = None;
        ctrl.open_input(&hub_id).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;

        // If a probe waiter was registered (Windows), it must STILL be alive (not 404)!
        // On non-Windows probe_drag_files returns instantly, so we also assert probe_waiters directly.
        let (pid, rx) = hub.shared.drag_handoff.lock().unwrap().register_probe();
        assert!(hub.complete_drag_probe(pid, vec!["C:\\ok.txt".into()]));
        assert_eq!(rx.await.unwrap(), vec!["C:\\ok.txt".to_string()]);

        hub.shutdown();
        ctrl.shutdown();
        let _ = std::fs::remove_dir_all(d_hub);
        let _ = std::fs::remove_dir_all(d_ctrl);
    }

    #[test]
    fn embedded_remote_session_does_not_lock_local_roaming_or_override_keymap() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("embedded-roam-lock");
        let mut policy = node.input_policy();
        policy.keymap = Some("windows_to_mac".to_string());
        node.set_input_policy(policy).unwrap();

        assert!(!node.remote_session_locks_local_roaming());
        assert!(!node.is_embedded_remote_session());
        assert_eq!(node.embedded_remote_session_peer(), None);
        assert_eq!(node.policy_keymap_name().as_deref(), Some("windows_to_mac"));

        let mut sm = RemoteSessionStateMachine::new();
        let _ = sm.request_sent();
        let _ = sm.accepted();
        let _ = sm.input_enabled();

        *node.shared.remote_session_keymap.lock().unwrap() = Some("mac_to_windows".to_string());
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_emb".into(),
                peer_id: "tdev_rd_host".into(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: true,
        });

        assert!(node.is_embedded_remote_session());
        assert!(
            !node.remote_session_locks_local_roaming(),
            "embedded RD must not lock local physical roaming"
        );
        assert_eq!(
            node.embedded_remote_session_peer().as_deref(),
            Some("tdev_rd_host")
        );
        assert_eq!(
            node.policy_keymap_name().as_deref(),
            Some("windows_to_mac"),
            "embedded RD must not override physical roaming keymap"
        );

        // Non-embedded legacy full-grab SessionController DOES lock roaming & override keymap.
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_legacy".into(),
                peer_id: "tdev_rd_host".into(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 2,
                last_activity_ms: 2,
            },
            machine: sm,
            embedded: false,
        });
        assert!(!node.is_embedded_remote_session());
        assert!(node.remote_session_locks_local_roaming());
        assert_eq!(node.embedded_remote_session_peer(), None);
        assert_eq!(node.policy_keymap_name().as_deref(), Some("mac_to_windows"));

        // Host SessionTarget also locks roaming.
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_target".into(),
                peer_id: "tdev_rd_viewer".into(),
                role: InputTunnelRole::SessionTarget,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 3,
                last_activity_ms: 3,
            },
            machine: sm,
            embedded: false,
        });
        assert!(node.remote_session_locks_local_roaming());

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn embedded_remote_session_keeps_neighbor_roaming_and_excludes_rd_target() {
        let (hub, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("embedded-neighbor");
        let peer_b = DeviceId::from_id_pk(&[71u8; 32]);
        let peer_c = DeviceId::from_id_pk(&[72u8; 32]);

        {
            let mut live = hub.shared.live.lock().unwrap();
            live.insert(peer_b.clone(), dummy_live_peer(&peer_b));
            live.insert(peer_c.clone(), dummy_live_peer(&peer_c));
        }
        {
            let mut layout = hub.shared.topology_layout.lock().unwrap();
            layout.neighbors.insert(
                DisplayEdge::Right,
                EdgeNeighbor {
                    peer_id: peer_b.to_string(),
                    peer_edge: DisplayEdge::Left,
                    offset: 0,
                },
            );
            layout.neighbors.insert(
                DisplayEdge::Bottom,
                EdgeNeighbor {
                    peer_id: peer_c.to_string(),
                    peer_edge: DisplayEdge::Top,
                    offset: 0,
                },
            );
        }

        // Open roaming tunnel & channel to peer_c while embedded RD targets peer_b.
        let (tx_c, _rx_c) = tokio::sync::mpsc::channel::<InnerFrame>(64);
        *hub.shared.input_out.lock().unwrap() = Some((1, tx_c));
        *hub.shared.input_out_peer.lock().unwrap() = Some(peer_c.clone());
        *hub.shared.input_peer.lock().unwrap() = Some(peer_c.clone());
        *hub.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_c".into(),
            peer_id: peer_c.to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: Some(DisplayEdge::Bottom),
            entry_x: None,
            entry_y: None,
            capture_width: Some(1920),
            capture_height: Some(1080),
            started_at_ms: 1,
            last_activity_ms: 1,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        let mut sm = RemoteSessionStateMachine::new();
        let _ = sm.request_sent();
        let _ = sm.accepted();
        let _ = sm.input_enabled();
        *hub.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_b".into(),
                peer_id: peer_b.to_string(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: true,
        });

        // RD peer_b is excluded from roaming targets/approaches/dials while peer_c remains active.
        assert_eq!(
            hub.configured_roaming_target(),
            Some((peer_c.clone(), Some(DisplayEdge::Bottom)))
        );
        assert_eq!(
            hub.approaching_topology_neighbor(1918, 540, 4, 0, 1920, 1080),
            None,
            "direct neighbor hosting embedded RD must not be approached for roaming"
        );
        assert_eq!(
            hub.approaching_topology_neighbor(960, 1078, 0, 4, 1920, 1080),
            Some((DisplayEdge::Bottom, peer_c.clone()))
        );
        assert!(
            hub.open_input(&peer_b).await.is_err(),
            "open_input must refuse dialing the active embedded RD peer"
        );
        assert!(
            hub.input_tunnel_attach(&peer_b.to_string(), Some(DisplayEdge::Right), None, None)
                .await
                .is_err(),
            "input_tunnel_attach must refuse attaching roaming to the active embedded RD peer"
        );

        // Physical edge crossing toward peer_c must succeed even while embedded RD to peer_b is open.
        let crossed = hub
            .drive_input_delta(960, 1080, 0, 10, 1920, 1080)
            .expect("crossing to peer_c must succeed during embedded RD");
        assert_eq!(crossed, Some(ScreenEdge::Bottom));
        assert_eq!(hub.input_engine_seat(), CursorSeat::Remote);
        assert!(hub.shared.active_input_tunnel.lock().unwrap().is_some());
        assert!(hub.input_channel_open_sync());

        hub.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// P0-1: calling `remote_session_start_with_options` while a session is already
    /// active must return an error WITHOUT leaking `remote_session_starting = true`.
    #[tokio::test]
    async fn remote_session_start_when_already_active_does_not_leak_starting_flag() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("rs-p0-1-no-leak");
        let peer = DeviceId::from_id_pk(&[81u8; 32]);
        node.shared
            .live
            .lock()
            .unwrap()
            .insert(peer.clone(), dummy_live_peer(&peer));

        let mut sm = RemoteSessionStateMachine::new();
        let _ = sm.request_sent();
        let _ = sm.accepted();
        let _ = sm.input_enabled();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_existing".into(),
                peer_id: peer.to_string(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: true,
        });

        let err = node
            .remote_session_start_with_options(
                &peer.to_string(),
                tetherly_core::RemoteSessionReason::UserInitiated,
                true,
                Some("smooth"),
            )
            .await
            .expect_err("already active session must fail");
        assert!(
            err.to_string().contains("already active"),
            "unexpected err: {err}"
        );
        assert!(
            !node.shared.remote_session_starting.load(Ordering::SeqCst),
            "remote_session_starting must be reset when SessionStartGuard drops"
        );
        assert_eq!(
            node.remote_session_status().map(|s| s.session_id),
            Some("rs_existing".to_string()),
            "failed start must not clobber the existing active session"
        );

        // Concurrent `remote_session_starting = true` is rejected with "already starting".
        node.shared
            .remote_session_starting
            .store(true, Ordering::SeqCst);
        let err2 = node
            .remote_session_start_with_options(
                &peer.to_string(),
                tetherly_core::RemoteSessionReason::UserInitiated,
                true,
                Some("smooth"),
            )
            .await
            .expect_err("concurrent start must fail");
        assert!(
            err2.to_string().contains("already starting"),
            "unexpected err2: {err2}"
        );
        assert!(
            node.remote_session_status().is_some(),
            "already starting check must not clear existing session"
        );
        node.shared
            .remote_session_starting
            .store(false, Ordering::SeqCst);

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// P1-1: for an embedded session whose 45719 `remote_session_input` is not open
    /// yet when `RemoteSessionRespFrame(accepted=true)` arrives, the state machine
    /// stops at `Streaming` instead of trying to send `Enter` on an unopened channel
    /// and prematurely claiming `Controlling`.
    #[tokio::test]
    async fn embedded_remote_session_resp_before_45719_open_transitions_to_streaming() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rs-p1-1-two-stage");
        let peer = DeviceId::from_id_pk(&[82u8; 32]);
        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_twostage".into(),
                peer_id: peer.to_string(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::Standard,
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
                session_id: "rs_twostage".into(),
                accepted: true,
                reject_reason: None,
                screen_width: 1920,
                screen_height: 1080,
                keymap_profile: None,
                timestamp_ms: 20,
            },
        )
        .await;

        let guard = node.shared.remote_session.lock().unwrap();
        let st = guard.as_ref().expect("session remains active");
        assert_eq!(
            st.machine.phase,
            tetherly_core::RemoteSessionPhase::Streaming,
            "embedded resp without open 45719 must land in Streaming, not Controlling"
        );
        assert_eq!(
            (st.state.screen_width, st.state.screen_height),
            (1920, 1080)
        );
        drop(guard);

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// P1-2 & P2-5: closed `remote_session_input` returns Err (instead of swallowing
    /// dead channel) and clears the dead slot; `receive_remote_session_close` clears
    /// `screen_last_error` for "operator", "operator ...", and "user disconnected";
    /// `rescue_seat_to_local` and `input_stop` cancel active `drag_handoff` state.
    #[tokio::test]
    async fn remote_session_input_closed_errors_and_close_clears_error_and_drag_cancel() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("rs-p1-2-p2-5");
        let peer = DeviceId::from_id_pk(&[83u8; 32]);
        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        sm.accepted().unwrap();
        sm.input_enabled().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_err".into(),
                peer_id: peer.to_string(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: true,
        });

        let (tx, rx) = mpsc::channel::<InnerFrame>(8);
        drop(rx);
        *node.shared.remote_session_input.lock().unwrap() = Some(RemoteSessionInputChannel {
            gen_id: 99,
            peer_id: peer.clone(),
            peer_addr: "127.0.0.1:45719".parse().unwrap(),
            tx,
            next_seq: 1,
            rem_x: 5000,
            rem_y: 5000,
            wheel_rem_x: 0.0,
            wheel_rem_y: 0.0,
        });
        let err = node
            .remote_session_inject_input(&[tetherly_api::RemoteInputItem::Move {
                x: 1000,
                y: 1000,
            }])
            .expect_err("closed remote_session_input must return Err");
        assert!(err.to_string().contains("closed"), "unexpected err: {err}");
        assert!(
            !node.remote_session_input_open_sync(),
            "dead channel must be cleared from remote_session_input"
        );

        for reason in ["operator", "operator stopped", "user disconnected"] {
            *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
                state: ActiveRemoteSessionState {
                    session_id: "rs_close_err".into(),
                    peer_id: peer.to_string(),
                    role: InputTunnelRole::SessionController,
                    direction: tetherly_core::RemoteSessionDirection::Standard,
                    allow_control: true,
                    screen_width: 1920,
                    screen_height: 1080,
                    started_at_ms: 1,
                    last_activity_ms: 1,
                },
                machine: sm,
                embedded: true,
            });
            *node.shared.screen_last_error.lock().unwrap() = Some("stale error".to_string());
            node.receive_remote_session_close(
                &peer,
                RemoteSessionCloseFrame {
                    session_id: "rs_close_err".into(),
                    reason: reason.into(),
                    timestamp_ms: 2,
                },
            )
            .await;
            assert_eq!(
                *node.shared.screen_last_error.lock().unwrap(),
                None,
                "reason '{reason}' must clear screen_last_error"
            );
        }

        // `rescue_seat_to_local` and `input_stop` cancel active `drag_handoff` state.
        {
            let mut dh = node.shared.drag_handoff.lock().unwrap();
            dh.local_lmb_down = true;
            dh.out = Some(crate::runtime::drag_handoff::OutgoingDrag {
                peer: peer.clone(),
                files: None,
                released: false,
                announced: Some(555),
                pulled: false,
            });
            dh.relayed = Some(crate::runtime::drag_handoff::RelayedDrag {
                source_peer: peer.clone(),
                target_peer: peer.clone(),
            });
        }
        node.rescue_seat_to_local(false);
        {
            let dh = node.shared.drag_handoff.lock().unwrap();
            assert!(!dh.local_lmb_down);
            assert!(dh.out.is_none());
            assert!(dh.relayed.is_none());
        }

        {
            let mut dh = node.shared.drag_handoff.lock().unwrap();
            dh.local_lmb_down = true;
            dh.out = Some(crate::runtime::drag_handoff::OutgoingDrag {
                peer: peer.clone(),
                files: None,
                released: false,
                announced: Some(556),
                pulled: false,
            });
        }
        node.input_stop().await.unwrap();
        {
            let dh = node.shared.drag_handoff.lock().unwrap();
            assert!(!dh.local_lmb_down);
            assert!(dh.out.is_none());
            assert!(dh.relayed.is_none());
        }

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// P1-10: embedded viewer rejects reverse `InputTunnelRequest` from the RD host,
    /// and `block_peer` / `unpair` / `disconnect_peer` tear down RD with that peer
    /// while preserving an unrelated peer's active roaming `input_seat`.
    #[tokio::test]
    async fn embedded_viewer_rejects_reverse_tunnel_and_block_unpair_preserve_unrelated_seat() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("rs-p1-10-trust");
        let rd_host = DeviceId::from_id_pk(&[84u8; 32]);
        let roam_peer = DeviceId::from_id_pk(&[85u8; 32]);
        {
            let mut trust = node.shared.trust.lock().unwrap();
            trust.peers.insert(
                rd_host.clone(),
                tetherly_core::TrustedPeer {
                    device_id: rd_host.clone(),
                    id_pk: [84u8; 32],
                    n_pk: [84u8; 32],
                    alias: "rd_host".into(),
                    paired_at: 1,
                    revoked: false,
                },
            );
            trust.peers.insert(
                roam_peer.clone(),
                tetherly_core::TrustedPeer {
                    device_id: roam_peer.clone(),
                    id_pk: [85u8; 32],
                    n_pk: [85u8; 32],
                    alias: "roam_peer".into(),
                    paired_at: 1,
                    revoked: false,
                },
            );
        }
        {
            let mut live = node.shared.live.lock().unwrap();
            live.insert(rd_host.clone(), dummy_live_peer(&rd_host));
            live.insert(roam_peer.clone(), dummy_live_peer(&roam_peer));
        }

        let mut sm = RemoteSessionStateMachine::new();
        sm.request_sent().unwrap();
        sm.accepted().unwrap();
        sm.input_enabled().unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_rev".into(),
                peer_id: rd_host.to_string(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: true,
        });

        // Reverse InputTunnelRequest from rd_host is rejected.
        node.receive_input_tunnel_request(
            &rd_host,
            InputTunnelRequestFrame {
                session_id: "tun_rev".into(),
                client_device_id: rd_host.to_string(),
                requested_edge: Some(DisplayEdge::Right),
                entry_x: None,
                entry_y: None,
                timestamp_ms: 1,
            },
        )
        .await;
        assert!(
            node.active_tunnel_role().is_none(),
            "reverse InputTunnelRequest from embedded RD host must be rejected"
        );

        // Active roaming seat owned by roam_peer.
        *node.shared.input_peer.lock().unwrap() = Some(roam_peer.clone());
        *node.shared.input_seat.lock().unwrap() = Some(CursorSeat::Remote);

        // `block_peer` on rd_host tears down RD while preserving roam_peer's Remote seat.
        node.block_peer(&rd_host.to_string(), Some("test block"))
            .await
            .unwrap();
        assert!(!node.remote_session_active());
        assert_eq!(node.input_seat(), Some(CursorSeat::Remote));
        assert_eq!(
            *node.shared.input_peer.lock().unwrap(),
            Some(roam_peer.clone())
        );

        // Re-register RD session and test `unpair` also tears down RD while preserving roam_peer's seat.
        node.unblock_peer(&rd_host.to_string()).await.unwrap();
        *node.shared.remote_session.lock().unwrap() = Some(RemoteSessionState {
            state: ActiveRemoteSessionState {
                session_id: "rs_unpair".into(),
                peer_id: rd_host.to_string(),
                role: InputTunnelRole::SessionController,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 2,
                last_activity_ms: 2,
            },
            machine: sm,
            embedded: true,
        });
        node.unpair(&rd_host).await;
        assert!(!node.remote_session_active());
        assert_eq!(node.input_seat(), Some(CursorSeat::Remote));
        assert_eq!(
            *node.shared.input_peer.lock().unwrap(),
            Some(roam_peer.clone())
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// P1-10: on a `SessionTarget` host, `Leave` (`ReleaseAll`) flushes held
    /// buttons/keys via `release_all_inputs()` and skips drag probe / cursor parking.
    #[tokio::test]
    async fn session_target_leave_flushes_held_inputs_and_skips_drag_probe_and_park() {
        let (host_cfg, d_host) = ephemeral_cfg("st-leave-host");
        let host = Node::start(host_cfg).unwrap();
        let host_run = host.clone_handle();
        tokio::spawn(async move {
            let _ = host_run.run().await;
        });

        let (ctrl_cfg, d_ctrl) = ephemeral_cfg("st-leave-ctrl");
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

        let pin = [7, 7, 7, 7, 7, 7, 7, 7];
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
                session_id: "rs_st_leave".into(),
                peer_id: ctrl_id.to_string(),
                role: InputTunnelRole::SessionTarget,
                direction: tetherly_core::RemoteSessionDirection::Standard,
                allow_control: true,
                screen_width: 1920,
                screen_height: 1080,
                started_at_ms: 1,
                last_activity_ms: 1,
            },
            machine: sm,
            embedded: false,
        });

        ctrl.open_remote_session_input(&host_id).await.unwrap();
        ctrl.send_remote_session_enter().unwrap();
        ctrl.send_remote_session_input_items(&[
            tetherly_api::RemoteInputItem::Button {
                mask: tetherly_core::BTN_LEFT,
                down: true,
            },
            tetherly_api::RemoteInputItem::Key {
                code: 0x41,
                down: true,
                mods: Some(0),
            },
        ])
        .unwrap();

        let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while host.input_sink_snapshot().buttons == 0 && tokio::time::Instant::now() < dl {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_ne!(host.input_sink_snapshot().buttons, 0);

        ctrl.send_remote_session_input_items(&[tetherly_api::RemoteInputItem::ReleaseAll])
            .unwrap();

        let dl2 = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let snap = host.input_sink_snapshot();
            if snap.buttons == 0 && snap.keys_down.is_empty() {
                break;
            }
            if tokio::time::Instant::now() > dl2 {
                panic!("SessionTarget ReleaseAll did not flush held inputs: {snap:?}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            !host
                .input_trace_snapshot()
                .iter()
                .any(|e| e.kind == "target_park"),
            "SessionTarget Leave must skip roaming edge cursor parking"
        );

        host.shutdown();
        ctrl.shutdown();
        let _ = std::fs::remove_dir_all(d_host);
        let _ = std::fs::remove_dir_all(d_ctrl);
    }

    #[test]
    fn forget_rescues_remote_input_engine_seat_only_for_owning_peer() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("forget-rescue");
        let owner = DeviceId::from_id_pk(&[31u8; 32]);
        let unrelated = DeviceId::from_id_pk(&[32u8; 32]);

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(tetherly_core::ScreenEdge::Right);
            let crossed = engine.local_move_delta(1919, 500, 4, 0);
            assert_eq!(crossed, Some(tetherly_core::ScreenEdge::Right));
            engine.drain();
        }
        *node.shared.input_peer.lock().unwrap() = Some(owner.clone());
        *node.shared.input_seat.lock().unwrap() = Some(CursorSeat::Remote);
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);

        // Forgetting an unrelated peer must not disturb `owner`'s live Remote seat.
        node.forget(&unrelated);
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);
        assert_eq!(*node.shared.input_peer.lock().unwrap(), Some(owner.clone()));

        // Forgetting the peer that owns `input_peer` must rescue `input_engine` back to Local.
        node.forget(&owner);
        assert_eq!(node.input_engine_seat(), CursorSeat::Local);
        assert_eq!(
            *node.shared.input_seat.lock().unwrap(),
            Some(CursorSeat::Local)
        );
        assert_eq!(*node.shared.input_peer.lock().unwrap(), None);

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn coalesce_outbound_move_collapses_consecutive_moves_and_preserves_button_order() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let mv1 = tetherly_core::InputEvent::move_to(1, 100, 100)
            .to_frame()
            .unwrap();
        let mv2 = tetherly_core::InputEvent::move_to(2, 250, 300)
            .to_frame()
            .unwrap();
        let mv3 = tetherly_core::InputEvent::move_to(3, 500, 600)
            .to_frame()
            .unwrap();
        let btn_down = tetherly_core::InputEvent::button(4, tetherly_core::BTN_LEFT, true)
            .to_frame()
            .unwrap();
        let mv4 = tetherly_core::InputEvent::move_to(5, 700, 800)
            .to_frame()
            .unwrap();

        tx.try_send(mv2).unwrap();
        tx.try_send(mv3).unwrap();
        tx.try_send(btn_down).unwrap();
        tx.try_send(mv4).unwrap();

        let (selected, pending) = Node::coalesce_outbound_move(mv1, &mut rx);
        let decoded = tetherly_core::InputEvent::from_frame(&selected).unwrap();
        assert_eq!(decoded.seq, 3);
        assert_eq!(
            decoded.kind,
            tetherly_core::InputKind::Move { x: 500, y: 600 }
        );

        let pending_frame = pending.expect("pending non-move button must follow move");
        let decoded_btn = tetherly_core::InputEvent::from_frame(&pending_frame).unwrap();
        assert_eq!(decoded_btn.seq, 4);
        assert_eq!(
            decoded_btn.kind,
            tetherly_core::InputKind::Button {
                mask: tetherly_core::BTN_LEFT,
                down: true
            }
        );

        // Next recv in rx preserves post-button Move(5) untouched.
        let (tail_selected, tail_pending) = Node::coalesce_outbound_move(pending_frame, &mut rx);
        assert_eq!(
            tetherly_core::InputEvent::from_frame(&tail_selected)
                .unwrap()
                .seq,
            4
        );
        assert!(tail_pending.is_none());

        let rem = rx.try_recv().expect("tail move 5 must still sit in rx");
        assert_eq!(tetherly_core::InputEvent::from_frame(&rem).unwrap().seq, 5);
    }

    #[tokio::test]
    async fn input_lock_blocks_crossing_rescues_remote_and_enforces_inbound_mode() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("lock-gate");
        let peer = DeviceId::from_id_pk(&[91u8; 32]);
        node.shared
            .live
            .lock()
            .unwrap()
            .insert(peer.clone(), dummy_live_peer(&peer));
        node.set_input_policy(crate::store::InputTunnelPolicy {
            edge: Some("right".into()),
            ..Default::default()
        })
        .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_out_peer.lock().unwrap() = Some(peer.clone());
        *node.shared.input_peer.lock().unwrap() = Some(peer.clone());
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_lock_gate".to_string(),
            peer_id: peer.to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: Some(tetherly_core::DisplayEdge::Right),
            entry_x: None,
            entry_y: None,
            capture_width: Some(1920),
            capture_height: Some(1080),
            started_at_ms: 1,
            last_activity_ms: 1,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        // Cross into Remote first.
        let crossed = node
            .drive_input_delta(1920, 540, 12, 0, 1920, 1080)
            .unwrap();
        assert_eq!(crossed, Some(ScreenEdge::Right));
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);

        // Lock with OutboundOnly -> rescues Remote back to Local, allows inbound.
        let st = node
            .set_input_lock(
                true,
                Some(crate::store::InputLockMode::OutboundOnly),
                None,
                false,
            )
            .unwrap();
        assert!(st.locked);
        assert_eq!(st.lock_reason.as_deref(), Some("manual"));
        assert_eq!(st.lock_mode, "outbound_only");
        assert_eq!(node.input_engine_seat(), CursorSeat::Local);
        assert!(!node.is_input_inbound_blocked());
        assert!(node.is_input_outbound_blocked());

        // Attempting edge push while locked stays Local.
        let while_locked = node
            .drive_input_delta(1920, 540, 20, 0, 1920, 1080)
            .unwrap();
        assert_eq!(while_locked, None);
        assert_eq!(node.input_engine_seat(), CursorSeat::Local);

        // Switching to Both blocks inbound as well.
        let st2 = node
            .set_input_lock(true, Some(crate::store::InputLockMode::Both), None, false)
            .unwrap();
        assert_eq!(st2.lock_mode, "both");
        assert!(node.is_input_inbound_blocked());

        // Unlock -> instant restoration without losing channel.
        let st3 = node.set_input_lock(false, None, None, false).unwrap();
        assert!(!st3.locked);
        assert!(!node.is_input_inbound_blocked());
        assert!(!node.is_input_outbound_blocked());
        assert!(node.input_channel_open_sync());
        let crossed_again = node
            .drive_input_delta(1920, 540, 20, 0, 1920, 1080)
            .unwrap();
        assert_eq!(crossed_again, Some(ScreenEdge::Right));
        while rx.try_recv().is_ok() {}

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn topology_policy_disabled_blocks_crossing_and_rescues_remote() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-pol-gate");
        let peer = DeviceId::from_id_pk(&[92u8; 32]);
        node.shared
            .live
            .lock()
            .unwrap()
            .insert(peer.clone(), dummy_live_peer(&peer));
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_out_peer.lock().unwrap() = Some(peer.clone());
        *node.shared.input_peer.lock().unwrap() = Some(peer.clone());
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_topo_gate".to_string(),
            peer_id: peer.to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: Some(tetherly_core::DisplayEdge::Right),
            entry_x: None,
            entry_y: None,
            capture_width: Some(1920),
            capture_height: Some(1080),
            started_at_ms: 1,
            last_activity_ms: 1,
            pre_arm_epoch: next_pre_arm_epoch(),
        });

        assert_eq!(
            node.drive_input_delta(1920, 540, 12, 0, 1920, 1080)
                .unwrap(),
            Some(ScreenEdge::Right)
        );
        assert_eq!(node.input_engine_seat(), CursorSeat::Remote);

        let mut topo_pol = node.topology_policy();
        topo_pol.enabled = false;
        node.set_topology_policy(topo_pol).unwrap();

        assert_eq!(node.input_engine_seat(), CursorSeat::Local);
        assert!(node.is_input_outbound_blocked());
        assert_eq!(
            node.drive_input_delta(1920, 540, 20, 0, 1920, 1080)
                .unwrap(),
            None
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn corner_lock_zone_blocks_corner_crossing_and_allows_mid_edge() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("corner-lock");
        let peer = DeviceId::from_id_pk(&[93u8; 32]);
        node.shared
            .live
            .lock()
            .unwrap()
            .insert(peer.clone(), dummy_live_peer(&peer));
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_out_peer.lock().unwrap() = Some(peer.clone());
        *node.shared.input_peer.lock().unwrap() = Some(peer.clone());
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_corner_gate".to_string(),
            peer_id: peer.to_string(),
            role: InputTunnelRole::Controller,
            requested_edge: Some(tetherly_core::DisplayEdge::Right),
            entry_x: None,
            entry_y: None,
            capture_width: Some(1920),
            capture_height: Some(1080),
            started_at_ms: 1,
            last_activity_ms: 1,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        node.set_input_policy(crate::store::InputTunnelPolicy {
            edge: Some("right".into()),
            ..Default::default()
        })
        .unwrap();

        // Top-right corner (1920, 5) within default 30px corner lock -> blocked.
        assert_eq!(
            node.drive_input_delta(1920, 5, 10, 0, 1920, 1080).unwrap(),
            None
        );
        assert_eq!(node.input_engine_seat(), CursorSeat::Local);

        // Mid-right edge (1920, 540) -> crosses cleanly.
        assert_eq!(
            node.drive_input_delta(1920, 540, 10, 0, 1920, 1080)
                .unwrap(),
            Some(ScreenEdge::Right)
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn patch_hotkeys_and_suspend_report_roundtrip() {
        let _guard = crate::platform::hotkeys::HOTKEY_TEST_LOCK.lock().unwrap();
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("hotkey-patch");
        let dto = node
            .patch_hotkeys_config(tetherly_api::HotkeysConfigPatch {
                toggle_lock: Some("Ctrl+Alt+K".into()),
                switch_next_peer: Some("Ctrl+Alt+N".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(dto.toggle_lock.as_deref(), Some("ctrl+alt+k"));
        assert_eq!(dto.switch_next_peer.as_deref(), Some("ctrl+alt+n"));

        let err = node
            .patch_hotkeys_config(tetherly_api::HotkeysConfigPatch {
                sync_clipboard: Some("ctrl+alt+k".into()),
                ..Default::default()
            })
            .expect_err("duplicate chord must be rejected");
        assert!(err.to_string().contains("duplicate"));

        let susp = node.suspend_hotkeys(25_000);
        assert!(susp.suspended);
        let resumed = node.suspend_hotkeys(0);
        assert!(!resumed.suspended);

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn target_idle_sweep_preserves_active_remote_target() {
        let (node, dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "target-idle-active",
                10_000,
            );
        node.update_input_policy(InputTunnelPolicyUpdate {
            idle_timeout_secs: Some(10),
            ..Default::default()
        })
        .unwrap();
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_active_target".to_string(),
            peer_id: "tdev_ctrl".to_string(),
            role: InputTunnelRole::Target,
            requested_edge: Some(DisplayEdge::Right),
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 10_000,
            last_activity_ms: 10_000,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        *node.shared.input_seat.lock().unwrap() = Some(CursorSeat::Remote);

        clock.set(50_000);
        let status = node.input_tunnel_status();
        assert!(
            status.active && status.session.is_some(),
            "active Target controlled at Remote seat must survive idle sweep"
        );
        assert_eq!(
            node.input_seat(),
            Some(CursorSeat::Remote),
            "Target session with Remote seat must remain Remote"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sync_target_tunnel_on_enter_restores_missing_slot() {
        let (node, dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "sync-target-none",
                20_000,
            );
        let peer_id = DeviceId::from_id_pk(&[71u8; 32]);

        assert!(node.shared.active_input_tunnel.lock().unwrap().is_none());
        node.sync_target_tunnel_on_enter(&peer_id);
        {
            let guard = node.shared.active_input_tunnel.lock().unwrap();
            let sess = guard.as_ref().expect("synthesized Target session");
            assert_eq!(sess.role, InputTunnelRole::Target);
            assert_eq!(sess.peer_id, peer_id.as_str());
            assert_eq!(sess.started_at_ms, 20_000);
            assert_eq!(sess.last_activity_ms, 20_000);
        }

        clock.set(22_000);
        // Same-peer re-enter is idempotent (keeps original session & timestamp).
        node.sync_target_tunnel_on_enter(&peer_id);
        {
            let guard = node.shared.active_input_tunnel.lock().unwrap();
            let sess = guard.as_ref().expect("kept Target session");
            assert_eq!(sess.peer_id, peer_id.as_str());
            assert_eq!(sess.last_activity_ms, 20_000);
        }

        // Different-peer enter updates the Target session to the new controller.
        let peer_b = DeviceId::from_id_pk(&[72u8; 32]);
        node.sync_target_tunnel_on_enter(&peer_b);
        {
            let guard = node.shared.active_input_tunnel.lock().unwrap();
            let sess = guard.as_ref().expect("switched Target session");
            assert_eq!(sess.peer_id, peer_b.as_str());
            assert_eq!(sess.last_activity_ms, 22_000);
        }

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn set_input_policy_with_edge_none_preserves_active_engine_edge() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("policy-preserve-edge");
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(ScreenEdge::Left);
        }

        let mut policy = node.input_policy();
        policy.edge = None;
        node.set_input_policy(policy).unwrap();

        assert_eq!(
            node.shared.input_engine.lock().unwrap().edge(),
            ScreenEdge::Left,
            "policy with edge=None must preserve the engine's current active edge"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn rescue_seat_to_local_drains_leave_and_resets_wheel_rem() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("rescue-leave-drain");
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.resize(1920, 1080);
            engine.local_move_delta(1920, 540, 2, 0);
            let _ = engine.drain();
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }
        *node.shared.input_seat.lock().unwrap() = Some(CursorSeat::Remote);
        *node.shared.input_wheel_rem.lock().unwrap() = (0.4, -0.6);

        let _ = node.rescue_seat_to_local(false);

        let frame = rx
            .try_recv()
            .expect("rescue must flush Leave over open channel");
        let ev = InputEvent::from_frame(&frame).unwrap();
        assert!(matches!(ev.kind, InputKind::Leave));
        assert_eq!(node.input_engine_seat(), CursorSeat::Local);
        assert_eq!(node.input_seat(), Some(CursorSeat::Local));
        assert_eq!(*node.shared.input_wheel_rem.lock().unwrap(), (0.0, 0.0));

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn drive_gesture_swipe_commits_with_strictly_monotonic_seq() {
        let (node, dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "gesture-seq-mono",
                1_000,
            );
        let peer_id = DeviceId::from_id_pk(&[72u8; 32]);
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        *node.shared.input_peer.lock().unwrap() = Some(peer_id.clone());
        node.shared
            .peer_platforms
            .lock()
            .unwrap()
            .insert(peer_id, "windows".to_string());
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.local_move_delta(100, 50, 2, 0);
            let _ = engine.drain();
        }
        node.set_gesture_map(tetherly_core::gesture_map::GestureMap {
            app_switch_mode: tetherly_core::gesture_map::AppSwitchMode::StickyChord,
            ..Default::default()
        })
        .unwrap();

        let mut client = tetherly_core::InputClient::new(tetherly_core::MemorySink::default());
        client.set_allow_keyboard(true);
        client.set_allow_mouse(true);
        let enter_seq = {
            let mut engine = node.shared.input_engine.lock().unwrap();
            let s = engine.next_seq();
            engine.note_seq(s);
            s
        };
        client.apply(InputEvent::enter(enter_seq)).unwrap();

        // Start chord at t=1000.
        node.drive_gesture_swipe(1).unwrap();
        let mut all_events = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            all_events.push(InputEvent::from_frame(&frame).unwrap());
        }
        assert!(!all_events.is_empty());

        // Expire chord silence window, then swipe again -> expired commit + fresh chord.
        clock.set(1_000 + tetherly_core::gesture_map::STICKY_CHORD_SILENCE_MS + 100);
        node.drive_gesture_swipe(1).unwrap();
        let mut burst1 = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            burst1.push(InputEvent::from_frame(&frame).unwrap());
        }
        assert!(
            burst1.len() >= 4,
            "expired commit + fresh chord must emit at least 4 events, got {}",
            burst1.len()
        );
        assert!(matches!(
            burst1[0].kind,
            InputKind::Key {
                code: 0xA4,
                down: false,
                ..
            }
        ));
        all_events.extend(burst1);

        // Interrupt active chord with non-chord swipe(0) -> commit Alt-up + TaskView.
        clock.set(1_000 + tetherly_core::gesture_map::STICKY_CHORD_SILENCE_MS + 200);
        node.drive_gesture_swipe(0).unwrap();
        let mut burst2 = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            burst2.push(InputEvent::from_frame(&frame).unwrap());
        }
        assert!(
            burst2.len() >= 2,
            "active chord commit + interrupting swipe must emit at least 2 events"
        );
        assert!(matches!(
            burst2[0].kind,
            InputKind::Key {
                code: 0xA4,
                down: false,
                ..
            }
        ));
        all_events.extend(burst2);

        for pair in all_events.windows(2) {
            assert!(
                pair[0].seq < pair[1].seq,
                "gesture event sequences must strictly increase: {} vs {}",
                pair[0].seq,
                pair[1].seq
            );
        }
        for ev in all_events {
            client.apply(ev).unwrap();
        }
        assert_eq!(
            client.dropped(),
            0,
            "no gesture event may be dropped for seq clash"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn drive_input_wheel_accumulates_fractional_speed_and_clears_on_return() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("wheel-sub-unit");
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));
        node.update_input_policy(InputTunnelPolicyUpdate {
            wheel_speed: Some(0.4),
            ..Default::default()
        })
        .unwrap();

        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.resize(1920, 1080);
            engine.local_move_delta(1920, 540, 2, 0);
            let _ = engine.drain();
            assert_eq!(engine.seat(), CursorSeat::Remote);
        }
        *node.shared.input_seat.lock().unwrap() = Some(CursorSeat::Remote);

        // 0.4 -> 0, 0.8 -> 0, 1.2 -> 1 (rem ~0.2).
        node.drive_input_wheel(0, 1).unwrap();
        assert!(rx.try_recv().is_err(), "0.4 must accumulate, not emit 1");
        node.drive_input_wheel(0, 1).unwrap();
        assert!(rx.try_recv().is_err(), "0.8 must accumulate, not emit 1");
        node.drive_input_wheel(0, 1).unwrap();
        let f = rx.try_recv().expect("1.2 must emit 1 whole wheel detent");
        let ev = InputEvent::from_frame(&f).unwrap();
        assert_eq!(ev.kind, InputKind::Wheel { dx: 0, dy: 1 });
        let rem_y = node.shared.input_wheel_rem.lock().unwrap().1;
        assert!(
            (rem_y - 0.2).abs() < 1e-6,
            "expected remaining fraction ~0.2, got {rem_y}"
        );

        let _ = node.rescue_seat_to_local(false);
        assert_eq!(
            *node.shared.input_wheel_rem.lock().unwrap(),
            (0.0, 0.0),
            "returning to Local seat must reset wheel fractional remainder"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn reverse_enforces_lock_corner_and_modifier_across_event_and_heartbeat() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("reverse-gates");
        let peer_id = DeviceId::from_id_pk(&[73u8; 32]);

        node.shared.topology_layout.lock().unwrap().display = DisplayRect::new(1920, 1080, 1.0);
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .config
            .corner_lock_size_px = 40;
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .neighbors
            .insert(
                DisplayEdge::Left,
                EdgeNeighbor {
                    peer_id: peer_id.to_string(),
                    peer_edge: DisplayEdge::Right,
                    offset: 0,
                },
            );
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(ScreenEdge::Left);
        }
        *node.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_rev_gates".into(),
            peer_id: peer_id.to_string(),
            role: InputTunnelRole::Target,
            requested_edge: Some(DisplayEdge::Right),
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 10_000,
            last_activity_ms: 10_000,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        node.shared.reverse_zone_dirty.store(true, Ordering::SeqCst);
        node.shared
            .reverse_local_owner
            .store(true, Ordering::SeqCst);

        // 1. Corner lock blocks maybe_auto_reverse and clears dwell state.
        let now = std::time::Instant::now();
        *node.shared.reverse_arm_since.lock().unwrap() = Some(now);
        *node.shared.reverse_last_tick.lock().unwrap() = Some(now);
        *node.shared.reverse_pinned_touch.lock().unwrap() = Some((now, 0, 10, 1920, 1080));
        node.maybe_auto_reverse(0, 10, -2, 0, 1920, 1080);
        assert!(node.shared.reverse_arm_since.lock().unwrap().is_none());
        assert!(node.shared.reverse_last_tick.lock().unwrap().is_none());
        assert!(node.shared.reverse_pinned_touch.lock().unwrap().is_none());
        assert!(node.shared.last_auto_reverse.lock().unwrap().is_none());

        // 2. Heartbeat also clears blocked corner anchor instead of advancing dwell.
        node.spawn_reverse_pinned_heartbeat();
        *node.shared.reverse_arm_since.lock().unwrap() =
            Some(now - std::time::Duration::from_millis(5_000));
        *node.shared.reverse_last_tick.lock().unwrap() = Some(now);
        *node.shared.reverse_pinned_touch.lock().unwrap() = Some((now, 0, 10, 1920, 1080));
        node.shared.reverse_dwell_wake.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(90)).await;
        assert!(
            node.shared.reverse_pinned_touch.lock().unwrap().is_none(),
            "heartbeat must clear corner-blocked anchor"
        );
        assert!(node.shared.last_auto_reverse.lock().unwrap().is_none());

        // 3. Outbound manual lock blocks away from corner as well.
        node.set_input_lock(true, None, None, false).unwrap();
        assert!(node.is_reverse_edge_blocked(0, 540, 1920, 1080));
        *node.shared.reverse_pinned_touch.lock().unwrap() =
            Some((std::time::Instant::now(), 0, 540, 1920, 1080));
        node.maybe_auto_reverse(0, 540, -2, 0, 1920, 1080);
        assert!(node.shared.last_auto_reverse.lock().unwrap().is_none());
        node.set_input_lock(false, None, None, false).unwrap();

        // 4. Crossing modifier blocks when configured modifier isn't held.
        node.shared
            .topology_layout
            .lock()
            .unwrap()
            .config
            .corner_lock_size_px = 0;
        assert!(!node.is_reverse_edge_blocked(0, 540, 1920, 1080));
        let mut pol = node.input_policy();
        pol.edge = None;
        pol.crossing_modifier = crate::store::CrossingModifier::Alt;
        node.set_input_policy(pol).unwrap();
        assert_eq!(
            node.is_reverse_edge_blocked(0, 540, 1920, 1080),
            !crate::platform::is_crossing_modifier_held(crate::store::CrossingModifier::Alt)
        );
        if !crate::platform::is_crossing_modifier_held(crate::store::CrossingModifier::Alt) {
            let t = std::time::Instant::now();
            *node.shared.reverse_pinned_touch.lock().unwrap() = Some((t, 0, 540, 1920, 1080));
            node.maybe_auto_reverse(0, 540, -2, 0, 1920, 1080);
            assert!(node.shared.reverse_pinned_touch.lock().unwrap().is_none());
            assert!(node.shared.last_auto_reverse.lock().unwrap().is_none());
        }

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn input_lock_snapshot_timed_expiration_cas_emits_once() {
        let (node, dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "lock-expiry-cas",
                10_000,
            );
        let snap = node.set_input_lock(true, None, Some(5), false).unwrap();
        assert!(snap.locked);
        assert_eq!(snap.expires_at_ms, Some(15_000));
        assert_ne!(
            node.shared
                .input_manual_lock_state
                .load(std::sync::atomic::Ordering::Acquire),
            0
        );

        let mut events = node.subscribe();
        while events.try_recv().is_ok() {}

        // Advance past expiration; call input_lock_snapshot repeatedly (and across threads).
        clock.set(16_000);
        let s1 = node.input_lock_snapshot();
        let s2 = node.input_lock_snapshot();
        assert!(!s1.locked);
        assert!(!s2.locked);
        assert_eq!(
            node.shared
                .input_manual_lock_state
                .load(std::sync::atomic::Ordering::Acquire),
            0
        );

        let expired_traces = node
            .input_trace_snapshot()
            .into_iter()
            .filter(|e| e.kind == "lock_expired")
            .count();
        assert_eq!(
            expired_traces, 1,
            "timed lock expiry CAS must emit lock_expired trace once"
        );
        assert!(events.try_recv().is_ok(), "first snapshot emits UiEvent");
        assert!(
            events.try_recv().is_err(),
            "subsequent snapshot calls must not duplicate UiEvent"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn send_input_events_never_sheds_move_after_enter() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("enter-move-noshed");
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        *node.shared.input_out.lock().unwrap() = Some((1, tx));

        let batch = vec![
            InputEvent::enter(1),
            InputEvent::move_to(2, 123, 456),
            InputEvent::move_to(3, 789, 100),
        ];
        node.send_input_events(batch, "test").unwrap();

        let f1 = rx.try_recv().expect("Enter preserved");
        let f2 = rx
            .try_recv()
            .expect("Move immediately following Enter must not be shed");
        assert_eq!(InputEvent::from_frame(&f1).unwrap().kind, InputKind::Enter);
        assert_eq!(
            InputEvent::from_frame(&f2).unwrap().kind,
            InputKind::Move { x: 123, y: 456 }
        );
        assert!(rx.try_recv().is_err(), "only the later stray Move is shed");

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn inset_target_cursor_after_leave_bounds_respects_negative_virtual_origin() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("inset-vdesktop");
        {
            let mut engine = node.shared.input_engine.lock().unwrap();
            engine.set_edge(ScreenEdge::Left);
        }
        // Left-aligned secondary monitor gives negative origin vx = -1920, vw = 3840.
        node.shared.input_sink.lock().unwrap().cursor = (0, 32_768);
        let res = node.inset_target_cursor_after_leave_bounds((-1920, 0, 3840, 1080));
        let (wx, _wy) = res.expect("left edge pin at x=0 must inset inward by 16px");
        assert_eq!(
            wx,
            -1920 + 16,
            "inset warp must translate into virtual desktop coordinates"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn hub_multi_neighbor_target_local_owner_switches_toward_other_neighbor() {
        let (hub, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("hub-target-switch");
        let left_peer = DeviceId::from_id_pk(&[74u8; 32]);
        let right_peer = DeviceId::from_id_pk(&[75u8; 32]);
        {
            let mut live = hub.shared.live.lock().unwrap();
            live.insert(left_peer.clone(), dummy_live_peer(&left_peer));
            live.insert(right_peer.clone(), dummy_live_peer(&right_peer));
        }
        {
            let mut layout = hub.shared.topology_layout.lock().unwrap();
            layout.display = DisplayRect::new(1920, 1080, 1.0);
            layout.neighbors.insert(
                DisplayEdge::Left,
                EdgeNeighbor {
                    peer_id: left_peer.to_string(),
                    peer_edge: DisplayEdge::Right,
                    offset: 0,
                },
            );
            layout.neighbors.insert(
                DisplayEdge::Right,
                EdgeNeighbor {
                    peer_id: right_peer.to_string(),
                    peer_edge: DisplayEdge::Left,
                    offset: 0,
                },
            );
        }
        *hub.shared.active_input_tunnel.lock().unwrap() = Some(ActiveInputTunnelSession {
            session_id: "tun_hub_target".into(),
            peer_id: left_peer.to_string(),
            role: InputTunnelRole::Target,
            requested_edge: Some(DisplayEdge::Right),
            entry_x: None,
            entry_y: None,
            capture_width: None,
            capture_height: None,
            started_at_ms: 10_000,
            last_activity_ms: 10_000,
            pre_arm_epoch: next_pre_arm_epoch(),
        });
        hub.shared.reverse_zone_dirty.store(true, Ordering::SeqCst);
        hub.shared.reverse_local_owner.store(true, Ordering::SeqCst);
        let now = std::time::Instant::now();
        *hub.shared.reverse_pinned_touch.lock().unwrap() = Some((now, 0, 540, 1920, 1080));

        // Move toward the opposite live neighbor (Right) while holding Target local ownership.
        let _ = hub.drive_input_delta(1918, 540, 6, 0, 1920, 1080);

        assert!(
            hub.shared.last_auto_reverse.lock().unwrap().is_none(),
            "must not hijack into reverse takeover toward left_peer while moving toward right_peer"
        );
        assert!(
            hub.shared.reverse_pinned_touch.lock().unwrap().is_none(),
            "switching toward another neighbor must clear stale reverse dwell anchor"
        );
        assert_eq!(
            *hub.shared.preferred_roam_target.lock().unwrap(),
            Some((DisplayEdge::Right, right_peer)),
            "hub Target owner approaching right_peer must retarget preferred_roam_target"
        );

        hub.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
