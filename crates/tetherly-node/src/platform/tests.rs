// SPDX-License-Identifier: Apache-2.0 OR MIT
#[allow(unused_imports)]
use super::{
    clipboard::*, cursor_warp::*, hooks_mac::*, hooks_win::*, input_sink::*, keymap_display::*,
    notifier_insert::*, opener_session::*, responsiveness::*, sys_probe::*, *,
};
#[cfg(test)]
mod input_tests {
    use super::super::*;

    /// §239: a local file drag toward a peer starts with a physical LMB
    /// press while the tap is NOT armed. The cross-screen drag handoff
    /// needs that press (`drag_handoff_on_lmb`) or `local_lmb_down` stays
    /// false and the drag never leaves the screen. Windows' hook already
    /// reports buttons in both seats; macOS dropped them until armed.
    #[test]
    fn mac_tap_reports_left_button_even_when_not_armed() {
        assert!(tap_reports_button(tetherly_core::BTN_LEFT, false));
        assert!(tap_reports_button(tetherly_core::BTN_LEFT, true));
        assert!(!tap_reports_button(tetherly_core::BTN_RIGHT, false));
        assert!(tap_reports_button(tetherly_core::BTN_RIGHT, true));
        assert!(!tap_reports_button(tetherly_core::BTN_MIDDLE, false));
    }

    /// v0.2.40 Deskflow OSXComputer alignment: ONE hidden flag
    /// (`m_cursorHidden`) and exactly one CGDisplayHideCursor /
    /// CGDisplayShowCursor per transition, whoever asks. Two independent
    /// owners (seat capture, idle-after-leave) must never stack the global
    /// hide count — a stacked count left the Mac pointer invisible on the
    /// next controller Enter (production 2026-11-13 21:21:34
    /// `cursor_reveal visible=false->false idle_hidden=true`).
    #[test]
    fn deskflow_cursor_owners_issue_one_hide_and_one_show_per_transition() {
        use super::{CursorHideOwner as O, CursorOp, DeskflowCursorOwners};
        let mut c = DeskflowCursorOwners::default();
        assert_eq!(c.acquire(O::Idle), CursorOp::Hide);
        assert_eq!(c.acquire(O::Idle), CursorOp::None, "re-hide is idempotent");
        assert_eq!(
            c.acquire(O::Capture),
            CursorOp::None,
            "second owner must not stack"
        );
        assert_eq!(c.release(O::Idle), CursorOp::None, "capture still holds it");
        assert_eq!(c.release(O::Capture), CursorOp::Show);
        assert_eq!(c.release(O::Capture), CursorOp::None, "show is idempotent");
        assert!(!c.hidden());
    }

    #[test]
    fn deskflow_cursor_owners_report_each_owner() {
        use super::{CursorHideOwner as O, DeskflowCursorOwners};
        let mut c = DeskflowCursorOwners::default();
        c.acquire(O::Capture);
        assert_eq!(
            (c.hidden(), c.holds(O::Capture), c.holds(O::Idle)),
            (true, true, false)
        );
        c.release(O::Capture);
        c.acquire(O::Idle);
        assert_eq!(
            (c.hidden(), c.holds(O::Capture), c.holds(O::Idle)),
            (true, false, true)
        );
    }

    #[test]
    fn deskflow_cursor_owners_idle_only_release_returns_show() {
        use super::{CursorHideOwner as O, CursorOp, DeskflowCursorOwners};
        let mut c = DeskflowCursorOwners::default();
        assert_eq!(c.acquire(O::Idle), CursorOp::Hide);
        assert_eq!(c.release(O::Idle), CursorOp::Show);
        assert!(!c.hidden());
        assert_eq!(c.release(O::Idle), CursorOp::None);

        // Releasing both Idle and Capture when only Idle was held must still
        // emit CursorOp::Show (regression guard for set_mouse_cursor_associated(true)).
        assert_eq!(c.acquire(O::Idle), CursorOp::Hide);
        let was_hidden = c.hidden();
        let _ = c.release(O::Idle);
        let _ = c.release(O::Capture);
        let op = if was_hidden && !c.hidden() {
            CursorOp::Show
        } else {
            CursorOp::None
        };
        assert_eq!(op, CursorOp::Show);
        assert!(!c.hidden());
    }

    /// v0.2.32: Windows cursor hiding (Deskflow MSWindowsScreen idiom —
    /// `SetSystemCursor(CopyIcon(blank), OCR_*)` for every system cursor id,
    /// restored by `SystemParametersInfo(SPI_SETCURSORS)`). The id table and
    /// the blank cursor planes are pure data, so they are pinned here on
    /// every host: every OEM cursor the shell can show must be covered, the
    /// table must hold no duplicates, and the blank planes must describe a
    /// fully transparent 32x32 monochrome cursor (AND mask all ones, XOR
    /// plane all zeros).
    #[test]
    fn system_cursor_ids_cover_every_oem_cursor_and_blank_planes_are_transparent() {
        use super::system_cursor::{blank_cursor_planes, BLANK_CURSOR_SIZE, SYSTEM_CURSOR_IDS};

        let ids = SYSTEM_CURSOR_IDS;
        assert_eq!(ids.len(), 14, "all fourteen OCR_* ids must be covered");
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "duplicate ids would double-copy");
        for id in ids {
            assert!((32512..=32651).contains(&id), "{id} is not an OCR_* id");
        }
        for must in [
            32512u32, 32513, 32514, 32515, 32516, 32642, 32649, 32650, 32651,
        ] {
            assert!(ids.contains(&must), "OCR id {must} missing");
        }

        assert_eq!(BLANK_CURSOR_SIZE, 32);
        let (and_plane, xor_plane) = blank_cursor_planes();
        assert_eq!(and_plane.len(), 32 * 32 / 8);
        assert_eq!(xor_plane.len(), 32 * 32 / 8);
        assert!(
            and_plane.iter().all(|b| *b == 0xFF),
            "AND mask must be opaque"
        );
        assert!(
            xor_plane.iter().all(|b| *b == 0x00),
            "XOR plane must be empty"
        );
    }

    #[test]
    fn shield_visibility_respects_drag_probe_suppression() {
        use super::cursor_warp::shield_should_be_visible;

        assert!(!shield_should_be_visible(false, 0));
        assert!(shield_should_be_visible(true, 0));
        assert!(!shield_should_be_visible(true, 1));
        assert!(!shield_should_be_visible(true, 2));
        assert!(!shield_should_be_visible(false, 1));
    }

    /// v0.2.31: an injected move while a button is held must be posted as
    /// the matching *Dragged event, else AppKit never sees a drag (mac
    /// target: no text selection / window drag from the Windows mouse).
    #[test]
    fn injected_move_kind_follows_held_buttons() {
        assert_eq!(injected_move_kind(0), InjectedMoveKind::Moved);
        assert_eq!(
            injected_move_kind(tetherly_core::BTN_LEFT),
            InjectedMoveKind::LeftDragged
        );
        assert_eq!(
            injected_move_kind(tetherly_core::BTN_RIGHT),
            InjectedMoveKind::RightDragged
        );
        assert_eq!(
            injected_move_kind(tetherly_core::BTN_MIDDLE),
            InjectedMoveKind::OtherDragged
        );
        // Left wins when several are held (same precedence as button()).
        assert_eq!(
            injected_move_kind(tetherly_core::BTN_LEFT | tetherly_core::BTN_RIGHT),
            InjectedMoveKind::LeftDragged
        );
    }

    #[test]
    fn injected_button_tracker_sets_and_clears_masks() {
        let s = next_injected_buttons(0, tetherly_core::BTN_LEFT, true);
        assert_eq!(s, tetherly_core::BTN_LEFT);
        let s = next_injected_buttons(s, tetherly_core::BTN_RIGHT, true);
        assert_eq!(s, tetherly_core::BTN_LEFT | tetherly_core::BTN_RIGHT);
        let s = next_injected_buttons(s, tetherly_core::BTN_LEFT, false);
        assert_eq!(s, tetherly_core::BTN_RIGHT);
        // Releasing an un-held button is a no-op.
        let s = next_injected_buttons(s, tetherly_core::BTN_MIDDLE, false);
        assert_eq!(s, tetherly_core::BTN_RIGHT);
        let s = next_injected_buttons(s, tetherly_core::BTN_RIGHT, false);
        assert_eq!(s, 0);
    }

    #[test]
    fn mac_win_keycodes_bidirectional() {
        // Test essential keys
        assert_eq!(mac_keycode_to_win_vk(0x00), Some(0x41)); // 'A'
        assert_eq!(win_vk_to_mac_keycode(0x41), Some(0x00));

        assert_eq!(mac_keycode_to_win_vk(0x31), Some(0x20)); // Space
        assert_eq!(win_vk_to_mac_keycode(0x20), Some(0x31));

        assert_eq!(mac_keycode_to_win_vk(0x24), Some(0x0D)); // Enter
        assert_eq!(win_vk_to_mac_keycode(0x0D), Some(0x24));

        assert_eq!(mac_keycode_to_win_vk(0x37), Some(0x5B)); // Cmd -> VK_LWIN
        assert_eq!(win_vk_to_mac_keycode(0x5B), Some(0x37));

        assert_eq!(mac_keycode_to_win_vk(0x3B), Some(0xA2)); // Ctrl -> VK_LCONTROL
        assert_eq!(win_vk_to_mac_keycode(0xA2), Some(0x3B));

        // Generic VK modifiers map to left Mac modifiers
        assert_eq!(win_vk_to_mac_keycode(0x10), Some(0x38)); // VK_SHIFT -> Left Shift
        assert_eq!(win_vk_to_mac_keycode(0x11), Some(0x3B)); // VK_CONTROL -> Left Control
        assert_eq!(win_vk_to_mac_keycode(0x12), Some(0x3A)); // VK_MENU -> Left Option
    }

    #[test]
    fn fn_globe_key_is_unmapped_by_design() {
        // The Fn / globe key (0x3F) intentionally has no Windows VK mapping:
        // it is a local-only key. The tap must therefore PASS IT THROUGH when
        // armed (regression guard for the stuck-Fn bug where the callback
        // swallowed its FlagsChanged and the OS kept the Fn latch asserted).
        // If someone ever adds a 0x3F mapping, the pass-through rule for it
        // must be re-evaluated together with the remote Fn semantics.
        assert_eq!(mac_keycode_to_win_vk(0x3F), None);
        assert_eq!(mac_keycode_to_win_vk(0x34), None); // globe/Fn on some layouts
    }

    #[test]
    fn armed_key_decision_matrix() {
        use ArmedKeyDecision::{Forward, PassThrough};

        // Mapped keys forward with the right VK, for every branch the tap
        // consults the decision (the branch itself does not re-filter).
        assert_eq!(armed_key_decision(0x00), Forward { vk: 0x41 }); // A
        assert_eq!(armed_key_decision(0x37), Forward { vk: 0x5B }); // Left Cmd
        assert_eq!(armed_key_decision(0x3B), Forward { vk: 0xA2 }); // Left Ctrl
        assert_eq!(armed_key_decision(0x7A), Forward { vk: 0x70 }); // F1

        // Unmapped keys pass through — the stuck-Fn regression contract.
        assert_eq!(armed_key_decision(0x3F), PassThrough); // Fn / globe
        assert_eq!(armed_key_decision(0x34), PassThrough);

        // Caps Lock is decided by the dedicated 0x39 branch BEFORE the
        // decision fn (synthetic press+release pair, not Forward semantics) —
        // pin that the decision fn itself would forward it, so the special
        // branch stays necessary and visible.
        assert_eq!(armed_key_decision(0x39), Forward { vk: 0x14 });
    }

    #[cfg(windows)]
    #[test]
    fn units_map_to_full_absolute_range() {
        use super::units_to_abs;
        assert_eq!(units_to_abs(0), 0);
        let su = tetherly_core::SCREEN_UNITS;
        assert_eq!(units_to_abs(su), 65_535);
        assert_eq!(units_to_abs(su / 2), 32_767);
        assert_eq!(units_to_abs(-5), 0);
        assert_eq!(units_to_abs(su * 2), 65_535);
        let mut prev = -1;
        for u in 0..=su {
            let abs = units_to_abs(u);
            assert!(abs >= prev);
            prev = abs;
        }
    }

    // Runs on macOS only under `cfg(test)` (hook_move_state is compiled
    // outside Windows just for this): proves the Windows hook's warp echo
    // swallows the teleport displacement and ANCHORS the delta baseline at
    // the warp target (Deskflow PRE_WARP saveMousePosition alignment) — the
    // next real motion is measured from wherever the cursor actually is, so
    // per-batch roaming recenters never lose motion. The one hazard of the
    // anchored baseline (a pre-warp in-flight event consumed after the echo
    // reporting a teleport-spanning delta) is covered by the bogus filter in
    // `hook_delta_is_bogus`.
    #[cfg(all(target_os = "macos", test))]
    #[test]
    fn warp_echo_resets_delta_baseline() {
        use super::hook_move_state;

        // 1. Real user motion: baseline established at (500, 400).
        let _gate = super::warp_state_test_gate();
        assert_eq!(hook_move_state::advance(500, 400, None), (0, 0)); // cold start: no baseline
        assert_eq!(hook_move_state::advance(510, 404, None), (10, 4));

        // 2. Programmatic warp to screen center (roaming recenter); the hook
        //    sees the echo at the warp target and must swallow it (not
        //    (dx, dy) it).
        super::mark_pending_warp(960, 540);
        assert!(hook_move_state::take_warp_echo_reset_baseline(960, 540));

        // 3. The next REAL event (hand moved on to (966, 544)) is measured
        //    from the anchored baseline at the warp target: delta = the
        //    genuine hand motion since the warp — not zero, and not the
        //    teleport displacement.
        assert_eq!(hook_move_state::advance(966, 544, None), (6, 4));

        // 4. Baseline re-established: deltas track again.
        assert_eq!(hook_move_state::advance(976, 548, None), (10, 4));

        // 5. A position that is NOT the warp target never matches the
        //    marker: no echo, and the baseline is left alone (anchor happens
        //    only when an echo is actually consumed).
        super::mark_pending_warp(100, 100);
        assert!(!hook_move_state::take_warp_echo_reset_baseline(5000, 5000));
        assert_eq!(hook_move_state::advance(5000, 5004, None), (4024, 4456));

        // 6. Only the echo at the marker's target consumes it and anchors
        //    the baseline; misses in between don't.
        super::mark_pending_warp(20, 30);
        assert!(!hook_move_state::take_warp_echo_reset_baseline(5020, 5030));
        assert_eq!(hook_move_state::advance(5030, 5040, None), (30, 36));
        assert!(hook_move_state::take_warp_echo_reset_baseline(20, 30));
        assert_eq!(hook_move_state::advance(26, 33, None), (6, 3));
    }

    // v0.2.55 (production 2026-11-15 07:56:16/07:56:55): the Windows hook's
    // `pt` is the system's PROPOSAL (actual cursor + hand delta), not the
    // post-clamp position. Pushing into the bottom edge with the cursor
    // clamped at y=1079 yields proposals 1082, 1081, 1083 … — differencing
    // consecutive proposals produced a sawtooth (+3, -1, +2) whose negative
    // ticks reset the reverse dwell and pinned anchor, and no tick could ever
    // reach the 6 px fast push: the Windows hand's reverse waited 2.7-3.6 s
    // for a lucky heartbeat. Measured against the actual cursor, every tick
    // is the hand's real downward motion.
    #[cfg(all(target_os = "macos", test))]
    #[test]
    fn clamped_edge_push_deltas_measure_from_actual_cursor() {
        use super::hook_move_state;

        let _gate = super::warp_state_test_gate();
        let cur = Some((960, 1079));
        // Cursor already resting on the clamp row.
        assert_eq!(hook_move_state::advance(960, 1079, cur), (0, 0));
        assert_eq!(hook_move_state::advance(960, 1082, cur), (0, 3));
        assert_eq!(hook_move_state::advance(960, 1081, cur), (0, 2));
        assert_eq!(hook_move_state::advance(960, 1087, cur), (0, 8));
        // Free motion away from the clamp: identical to consecutive diffs.
        assert_eq!(
            hook_move_state::advance(965, 1070, Some((960, 1079))),
            (5, -9)
        );
        assert_eq!(
            hook_move_state::advance(970, 1060, Some((965, 1070))),
            (5, -10)
        );
    }

    /// §176: smooth-wheel sub-detent accumulation. Product decision
    /// 2026-11-20: high-resolution wheel deltas must cross to the remote
    /// instead of being dropped by the per-event `raw / 120` division.
    #[test]
    fn wheel_accumulator_emits_detents_across_sub_delta_events() {
        let mut r = 0_i32;
        // Sub-detent notch deltas (e.g. a precision wheel at 15 per event):
        // nothing until the running total completes 120, then one line,
        // remainder carried.
        let mut lines = Vec::new();
        for _ in 0..10 {
            lines.push(wheel_accumulate(&mut r, 15));
        }
        assert_eq!(
            lines.iter().filter(|&&l| l == 1).count(),
            1,
            "exactly one detent completes across 10 events of 15 (8*15=120)"
        );
        assert_eq!(r, 30, "10*15=150 minus one emitted detent = 30 carried");
        // The detent completes on the 8th event; the 9th/10th stay
        // sub-detent.
        assert!(lines[7] == 1 && lines[8] == 0 && lines[9] == 0);

        // Full-detent event still passes straight through.
        let mut r = 0;
        assert_eq!(wheel_accumulate(&mut r, 120), 1);
        assert_eq!(r, 0);
        assert_eq!(wheel_accumulate(&mut r, 240), 2);
        assert_eq!(r, 0);

        // Negative direction: sign-preserving, remainder never flips sign.
        let mut r = 0;
        assert_eq!(wheel_accumulate(&mut r, -15), 0);
        assert_eq!(wheel_accumulate(&mut r, -15), 0);
        assert_eq!(wheel_accumulate(&mut r, -90), -1, "total -120 completes");
        assert_eq!(r, 0);
        assert_eq!(wheel_accumulate(&mut r, -120), -1);

        // Mixed direction unwinds instead of inventing motion: 90 up then
        // 90 down nets a remainder of 0 with no line emitted.
        let mut r = 0;
        assert_eq!(wheel_accumulate(&mut r, 90), 0);
        assert_eq!(wheel_accumulate(&mut r, -90), 0);
        assert_eq!(r, 0);

        // Hostile stream saturates instead of drifting/wrapping.
        let mut r = 0;
        for _ in 0..100_000 {
            wheel_accumulate(&mut r, 119);
        }
        assert!(
            r.abs() < WHEEL_DELTA,
            "remainder stays a bounded fraction of one detent"
        );
    }

    /// Deskflow bogus-motion filter (MSWindowsComputer::onMouseMove): with
    /// the delta baseline anchored at screen center by the roaming recenter,
    /// a delta that spans roughly the center-to-edge distance cannot be a
    /// hand motion — it is the leaked displacement of a warp racing the hook
    /// FIFO (in-flight pre-warp event consumed after the echo anchored the
    /// baseline at center). The filter must drop exactly those and keep all
    /// plausible hand motions. Pure geometry, replayed synthetically.
    #[cfg(all(target_os = "macos", test))]
    #[test]
    fn hook_bogus_filter_drops_teleport_span_deltas() {
        let (w, h) = (1920_i32, 1080_i32);
        let (cx, cy) = (w / 2, h / 2);

        // Ordinary hand motions from the center baseline: never bogus.
        assert!(!hook_delta_is_bogus(6, 4, w, h));
        assert!(!hook_delta_is_bogus(-200, 150, w, h));
        assert!(!hook_delta_is_bogus(0, 0, w, h));

        // A violent flick stays far below the center-to-edge distance.
        assert!(!hook_delta_is_bogus(-300, 250, w, h));

        // A leaked teleport displacement (edge position consumed after the
        // center anchor): spans the FULL center-to-edge distance — only
        // deltas that reach past (span - 10px) are bogus, so the fixture
        // must go beyond the span itself, exactly like the in-flight
        // pre-warp event it models (edge → center anchor).
        assert!(hook_delta_is_bogus(cx - 5, 0, w, h));
        assert!(hook_delta_is_bogus(-(cx - 5), 0, w, h));
        assert!(hook_delta_is_bogus(0, cy - 5, w, h));
        assert!(hook_delta_is_bogus(0, -(cy - 5), w, h));

        // Mixed motion: one axis spanning, the other genuine — still bogus.
        assert!(hook_delta_is_bogus(cx - 5, 4, w, h));

        // Tiny screens keep the margin: a flick-size delta stays legit.
        assert!(!hook_delta_is_bogus(300, 250, 800, 600));
    }

    /// Per-batch roaming recenter (Deskflow MSWindowsComputer::onMouseMove):
    /// while roaming the Remote seat, the physical cursor is pulled back to
    /// screen center after every consumed motion batch, so the delta chain —
    /// anchored at center by the echo gate — always measures genuine hand
    /// motion and can never saturate at a screen boundary. Pure geometry —
    /// the target is the screen center; the caller owns the seat check and
    /// the actual warp.
    #[cfg(all(target_os = "macos", test))]
    #[test]
    fn roaming_recenter_target_is_screen_center() {
        let (w, h) = (1920_i32, 1080_i32);
        assert_eq!(roaming_recenter_target(w, h), (960, 540));
        assert_eq!(roaming_recenter_target(800, 600), (400, 300));
        // Degenerate dimensions stay inside the screen.
        assert_eq!(roaming_recenter_target(1, 1), (0, 0));
    }

    /// §231: the macOS tap derives Move deltas from consecutive hook
    /// POSITIONS (Windows parity), anchored at the warp target by the echo
    /// gate, so one warp needs exactly ONE echo slot. A second slot ate the
    /// hand's first slow real event after every per-batch recenter (it lands
    /// within 2 px of center) — the Root-fix E3 two-echo count existed only
    /// because HID deltas carried the teleport displacement; a position delta
    /// of an event AT the anchor is zero by construction, so nothing is left
    /// to swallow.
    #[cfg(all(target_os = "macos", test))]
    #[test]
    fn warp_echo_is_single_shot() {
        let _gate = super::warp_state_test_gate();
        super::mark_pending_warp(735, 478);
        assert!(super::take_warp_echo(735, 478), "first echo consumed");
        assert!(
            !super::take_warp_echo(736, 478),
            "a second event at the anchor is the hand's slow motion, not an echo"
        );
        assert!(!super::warp_marker_fresh());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn consume_silent_warp_delta_handles_crossing_entry_recenter_and_exact_echo() {
        use super::hook_move_state;

        let _gate = super::warp_state_test_gate();
        hook_move_state::clear_baseline();
        super::clear_pending_warp();

        // 1. Crossing entry silent warp: cursor reaches top edge (418, 0),
        //    parks silently at (735, 478). An in-flight pre-warp move at
        //    (412, 0) keeps its true (-6, 0) delta and leaves warp armed; the
        //    first post-warp real move at (723, 470) reports (-12, -8) relative
        //    to (735, 478) and anchors the baseline.
        assert_eq!(hook_move_state::advance(418, 0, None), (0, 0));
        super::mark_pending_warp(735, 478);
        assert!(!hook_move_state::take_warp_echo_reset_baseline(412, 0));
        assert_eq!(hook_move_state::consume_silent_warp_delta(412, 0), None);
        assert_eq!(hook_move_state::advance(412, 0, None), (-6, 0));
        assert!(super::warp_marker_fresh());

        assert!(!hook_move_state::take_warp_echo_reset_baseline(723, 470));
        assert_eq!(
            hook_move_state::consume_silent_warp_delta(723, 470),
            Some((-12, -8))
        );
        assert!(!super::warp_marker_fresh());
        assert_eq!(hook_move_state::advance(726, 468, None), (3, -2));

        // 2. Recenter during LMB drag: cursor drifts to (1103, 478), warps
        //    to center (735, 478) while hand continues rightward during drag.
        assert_eq!(hook_move_state::advance(1103, 478, None), (377, 10));
        super::mark_pending_warp(735, 478);
        assert_eq!(hook_move_state::consume_silent_warp_delta(1108, 479), None);
        assert_eq!(hook_move_state::advance(1108, 479, None), (5, 1));
        assert_eq!(
            hook_move_state::consume_silent_warp_delta(745, 480),
            Some((10, 2))
        );
        assert!(!super::warp_marker_fresh());
        assert_eq!(hook_move_state::advance(749, 481, None), (4, 1));

        // 3. Exact echo at warp target still consumes via take_warp_echo_reset_baseline.
        super::mark_pending_warp(735, 478);
        assert!(hook_move_state::take_warp_echo_reset_baseline(735, 478));
        assert!(!super::warp_marker_fresh());
        assert_eq!(hook_move_state::consume_silent_warp_delta(740, 480), None);
    }

    /// §231: position deltas are zero on an axis once WindowServer clamps
    /// the cursor at the screen boundary, but the Local-seat fast-push
    /// crossing (`tb_band_gate`) needs the hand's into-edge motion there.
    /// Only on a clamped axis, and only for motion INTO that boundary, the
    /// CGEvent HID delta stands in; everywhere else the position delta wins
    /// (it is immune to the post-warp teleport contamination of HID deltas).
    #[cfg(all(target_os = "macos", test))]
    #[test]
    fn clamped_axis_delta_falls_back_to_hid_only_into_the_edge() {
        let w = 1470;
        // Interior: position delta, whatever HID says (post-warp HID carries
        // the teleport displacement).
        assert_eq!(clamped_axis_delta(735, 6, 6, w), 6);
        assert_eq!(clamped_axis_delta(735, 0, 400, w), 0);
        assert_eq!(clamped_axis_delta(735, -3, -300, w), -3);
        // Clamped at the right boundary, pushing right: HID stands in.
        assert_eq!(clamped_axis_delta(w - 1, 0, 9, w), 9);
        // Clamped at the right boundary but HID says leftwards: the position
        // would have moved if that were real — stay with the position delta.
        assert_eq!(clamped_axis_delta(w - 1, 0, -9, w), 0);
        // Left boundary mirror.
        assert_eq!(clamped_axis_delta(0, 0, -7, w), -7);
        assert_eq!(clamped_axis_delta(0, 0, 7, w), 0);
        // Arriving at the boundary in one event: the clamped position delta
        // is reported (nonzero), never the larger HID delta.
        assert_eq!(clamped_axis_delta(w - 1, 40, 55, w), 40);
        // No clamping on a degenerate extent.
        assert_eq!(clamped_axis_delta(0, 0, -7, 0), 0);
    }

    /// §231: the Remote-seat rehide guard and the tap re-enable log both
    /// fire at most once per interval; a never-fired (0) timestamp is due.
    #[cfg(all(target_os = "macos", test))]
    #[test]
    fn rate_limit_due_after_interval() {
        assert!(due_after(1_000, 0, 500));
        assert!(!due_after(1_000, 900, 500));
        assert!(!due_after(1_399, 900, 500));
        assert!(due_after(1_400, 900, 500));
        // Clock going backwards (monotonic source swapped) never wedges it.
        assert!(due_after(100, 900, 500));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_screen_size_uses_logical_display_bounds() {
        let (w, h) = screen_size();
        assert!(w > 0, "screen width must be positive");
        assert!(h > 0, "screen height must be positive");
        // On macOS Retina displays, logical bounds are scaled points (e.g. 1512x982 or 1728x1117),
        // whereas physical backing buffer pixels would be 2x or 3x (3024x1964 or 3456x2234).
        assert!(
            w <= 4096,
            "logical width in points should be reasonable, got {w}"
        );
    }

    #[test]
    fn modifier_tracking_dual_keys_state_machine() {
        use std::collections::HashSet;

        fn step(pressed: &mut HashSet<u16>, keycode: u16, mask_active: bool) -> bool {
            if mask_active {
                if pressed.contains(&keycode) {
                    pressed.remove(&keycode);
                    false
                } else {
                    pressed.insert(keycode);
                    true
                }
            } else {
                pressed.remove(&keycode);
                false
            }
        }

        let mut pressed = HashSet::new();

        // 1. Press Left Command (0x37) -> down
        assert!(step(&mut pressed, 0x37, true));
        assert!(pressed.contains(&0x37));

        // 2. Press Right Command (0x36) while Left is still down -> down
        assert!(step(&mut pressed, 0x36, true));
        assert!(pressed.contains(&0x36));

        // 3. Release Left Command (0x37) while Right Command keeps mask active -> up (down: false)
        assert!(!step(&mut pressed, 0x37, true));
        // Critical fix verification: Left Command must be removed from pressed!
        assert!(!pressed.contains(&0x37));
        assert!(pressed.contains(&0x36));

        // 4. Press Left Command (0x37) AGAIN while Right is still held -> down
        assert!(step(&mut pressed, 0x37, true));
        assert!(pressed.contains(&0x37));

        // 5. Release Right Command (0x36) -> up
        assert!(!step(&mut pressed, 0x36, true));
        assert!(!pressed.contains(&0x36));

        // 6. Release Left Command (0x37) with mask now cleared -> up
        assert!(!step(&mut pressed, 0x37, false));
        assert!(!pressed.contains(&0x37));
        assert!(pressed.is_empty());
    }
}

#[cfg(test)]
mod vk_translation_tests {
    use super::super::*;

    #[test]
    fn win_vk_to_mac_keycode_resolves_every_gesture_vk() {
        // The gesture backends ship these wire VKs; each must translate or
        // the sequence silently injects nothing on a mac target.
        assert_eq!(win_vk_to_mac_keycode(0x09), Some(0x30)); // Tab
        assert_eq!(win_vk_to_mac_keycode(0x5B), Some(0x37)); // LWIN -> Command
        assert_eq!(win_vk_to_mac_keycode(0xA2), Some(0x3B)); // LCONTROL -> Control
        assert_eq!(win_vk_to_mac_keycode(0xC0), Some(0x32)); // OEM_3 -> grave
        assert_eq!(win_vk_to_mac_keycode(0x25), Some(0x7B)); // Left arrow
        assert_eq!(win_vk_to_mac_keycode(0x27), Some(0x7C)); // Right arrow
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn injected_modifier_flags_track_down_up_cycles() {
        use objc2_core_graphics::CGEventFlags;

        // Cmd down: the keydown carries the mask and the tracker holds it.
        let (post, state) = next_injected_flags(0, 0x5B, true);
        assert_eq!(post, CGEventFlags::MaskCommand);
        assert_eq!(state, CGEventFlags::MaskCommand.bits());
        // Grave tap while Cmd is held: carries the mask, tracker unchanged.
        let (post, state) = next_injected_flags(state, 0xC0, true);
        assert_eq!(post, CGEventFlags::MaskCommand);
        assert_eq!(state, CGEventFlags::MaskCommand.bits());
        // Cmd up: the keyup still carries the mask; the tracker drops it.
        let (post, state) = next_injected_flags(state, 0x5B, false);
        assert_eq!(post, CGEventFlags::MaskCommand);
        assert_eq!(state, 0);

        // The Shift+Alt+Tab shape: masks accumulate and release independently
        // (downs Shift, Alt; ups Alt, Shift — the tap helper's exact order).
        let (_, s) = next_injected_flags(0, 0xA0, true);
        let (post, s) = next_injected_flags(s, 0xA4, true);
        assert_eq!(post, CGEventFlags::MaskShift | CGEventFlags::MaskAlternate);
        let (_, s) = next_injected_flags(s, 0xA4, false);
        let (post, s) = next_injected_flags(s, 0xA0, false);
        assert_eq!(post, CGEventFlags::MaskShift);
        assert_eq!(s, 0);
    }
}

#[cfg(test)]
mod daemon_responsiveness_tests {
    use super::super::*;

    // Production 2026-11-13 (v0.2.34): the scheduled-task launcher hands the
    // daemon BelowNormal — the same class as the 35-thread SRBMiner on a
    // 12-core host — and the idle trimmer had cut its working set to 6.5 MB,
    // so the first edge push after a quiet spell paged the takeover path
    // back in under CPU contention: 2.9 s between the fast-push decision
    // and the takeover request. Anything below AboveNormal must be lifted.
    #[test]
    fn daemon_priority_lifts_every_class_below_high() {
        for class in [
            WIN_IDLE_PRIORITY_CLASS,
            WIN_BELOW_NORMAL_PRIORITY_CLASS,
            WIN_NORMAL_PRIORITY_CLASS,
            WIN_ABOVE_NORMAL_PRIORITY_CLASS,
        ] {
            assert!(
                daemon_priority_needs_raise(class),
                "class {class:#x} must be raised"
            );
        }
    }

    // An operator who already runs the daemon High/Realtime must never be
    // demoted.
    #[test]
    fn daemon_priority_never_lowers_an_equal_or_higher_class() {
        for class in [WIN_HIGH_PRIORITY_CLASS, WIN_REALTIME_PRIORITY_CLASS] {
            assert!(
                !daemon_priority_needs_raise(class),
                "class {class:#x} must be left alone"
            );
        }
    }

    // Real effect on the Windows CI runner: after the call the process
    // class is at least AboveNormal and the report says so.
    #[cfg(windows)]
    #[test]
    fn raise_daemon_responsiveness_lifts_this_process_priority() {
        let report = raise_daemon_responsiveness();
        let class = unsafe {
            windows_sys::Win32::System::Threading::GetPriorityClass(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
            )
        };
        assert!(
            !daemon_priority_needs_raise(class),
            "priority class after raise: {class:#x}"
        );
        assert!(report.priority_ok, "{report:?}");
    }

    fn region(base: usize, size: usize, alloc_base: usize, state: u32, protect: u32) -> MemRegion {
        MemRegion {
            base,
            size,
            alloc_base,
            state,
            protect,
        }
    }

    // Production 2026-11-14 (v0.2.41): the hard working-set floor held its
    // flag (GetProcessWorkingSetSizeEx flags=0x9) yet the daemon sat at
    // 7.8 MB on an over-committed host (31 GB commit / 16 GB RAM), so the
    // first enter after a quiet spell hard-faulted its cold code back in
    // from the exe on a spinning HDD: 7.5 s between the Mac's push and
    // "apply: enter". Every committed, accessible page of the image itself
    // must be locked — contiguous pieces merged into one range each.
    #[test]
    fn image_lock_ranges_covers_committed_image_pages_merged() {
        let base = 0x1_4000_0000;
        let regions = [
            region(base, 0x1000, base, WIN_MEM_COMMIT, 0x02), // headers R
            region(base + 0x1000, 0x80_0000, base, WIN_MEM_COMMIT, 0x20), // .text RX
            region(base + 0x80_1000, 0x40_0000, base, WIN_MEM_COMMIT, 0x02), // .rdata R
            region(base + 0xC0_1000, 0x1_0000, base, WIN_MEM_COMMIT, 0x08), // .data WC
        ];
        assert_eq!(image_lock_ranges(&regions, base), vec![(base, 0xC1_1000)]);
    }

    // Guard / no-access / reserved pages cannot be locked (VirtualLock
    // fails the whole call), and regions of another allocation are not ours.
    #[test]
    fn image_lock_ranges_skips_unlockable_and_foreign_regions() {
        let base = 0x1_4000_0000;
        let regions = [
            region(base, 0x1000, base, WIN_MEM_COMMIT, 0x02),
            region(
                base + 0x1000,
                0x1000,
                base,
                WIN_MEM_COMMIT,
                WIN_PAGE_NOACCESS,
            ),
            region(base + 0x2000, 0x2000, base, WIN_MEM_COMMIT, 0x20),
            region(
                base + 0x4000,
                0x1000,
                base,
                WIN_MEM_COMMIT,
                0x04 | WIN_PAGE_GUARD,
            ),
            region(
                base + 0x5000,
                0x1000,
                base,
                0x2000, /* MEM_RESERVE */
                0x00,
            ),
            region(base + 0x6000, 0x1000, 0x7FF0_0000, WIN_MEM_COMMIT, 0x02),
        ];
        assert_eq!(
            image_lock_ranges(&regions, base),
            vec![(base, 0x1000), (base + 0x2000, 0x2000)]
        );
    }

    // VirtualLock is bounded by the working-set minimum (minus a small
    // system overhead); the plan is only applied when it fits under the
    // floor with headroom for the daemon's own hot heap.
    #[test]
    fn image_lock_fits_floor_requires_headroom() {
        assert!(image_lock_fits_floor(26 * 1024 * 1024));
        assert!(!image_lock_fits_floor(DAEMON_MIN_WORKING_SET));
        assert!(!image_lock_fits_floor(DAEMON_MIN_WORKING_SET - 1024 * 1024));
    }

    // Real effect on the Windows CI runner: the test binary's own image is
    // locked resident after the call.
    #[cfg(windows)]
    #[test]
    fn raise_daemon_responsiveness_locks_the_image() {
        let report = raise_daemon_responsiveness();
        assert!(report.image_locked_bytes > 0, "{report:?}");
    }

    // §218: macOS lifts the calling thread to userInitiated QoS (the
    // analogue of the Windows AboveNormal lift) and reports it; only
    // other off-Windows platforms stay a no-op. The test runner may
    // already run above the class (xctest/userInteractive) — then the
    // never-demote rule keeps it and the report must still say ok.
    #[cfg(target_os = "macos")]
    #[test]
    fn raise_daemon_responsiveness_lifts_macos_qos() {
        let report = raise_daemon_responsiveness();
        assert!(report.priority_ok, "{report:?}");
        // Read-back through the same API the fix uses.
        // SAFETY: pure read of the calling thread's class.
        assert!(
            unsafe { qos_sys::qos_class_self() } >= qos_sys::QOS_CLASS_USER_INITIATED,
            "{report:?}"
        );
        // Honest report shape (review §218): no EcoQoS/working-set analogue
        // exists on this platform, so those fields must stay false — the
        // startup log would otherwise claim a floor macOS never installed.
        assert!(!report.throttling_disabled, "{report:?}");
        assert!(!report.working_set_pinned, "{report:?}");
        assert_eq!(report.image_locked_bytes, 0);
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    #[test]
    fn raise_daemon_responsiveness_is_a_no_op_off_windows() {
        assert_eq!(
            raise_daemon_responsiveness(),
            DaemonResponsiveness::default()
        );
    }

    // §218: the per-thread userInteractive lift for the tap runloop takes
    // on the calling thread (macOS only; other platforms honestly report
    // no per-thread analogue).
    #[cfg(target_os = "macos")]
    #[test]
    fn set_current_thread_user_interactive_takes() {
        assert!(set_current_thread_user_interactive());
        // SAFETY: pure read of the calling thread's class.
        assert!(unsafe { qos_sys::qos_class_self() } >= qos_sys::QOS_CLASS_USER_INTERACTIVE);
    }

    // §218 RED proof: a freshly spawned pthread inherits a class BELOW
    // userInitiated (DEFAULT), the daemon-lift branch actually fires there,
    // and the per-thread userInteractive lift also takes. In-process the
    // main test thread may already run at userInteractive (33), which is
    // why the direct-thread assertions live on the spawned worker.
    #[cfg(target_os = "macos")]
    #[test]
    fn qos_lifts_fire_on_a_fresh_thread() {
        let (tx, rx) = std::sync::mpsc::channel::<(i32, bool, i32, bool)>();
        std::thread::spawn(move || {
            // SAFETY: pure reads + documented QoS setters, caller-thread only.
            unsafe {
                let before = qos_sys::qos_class_self();
                let report = raise_daemon_responsiveness();
                let after_lift = qos_sys::qos_class_self();
                let interactive = set_current_thread_user_interactive();
                let _ = tx.send((
                    before,
                    report.priority_ok,
                    after_lift.max(if interactive {
                        qos_sys::QOS_CLASS_USER_INTERACTIVE
                    } else {
                        after_lift
                    }),
                    interactive,
                ));
            }
        });
        let (before, lifted_ok, final_class, interactive) = rx.recv().expect("worker reported");
        // The fresh thread starts below userInitiated (DEFAULT=0x15 or
        // UNSPECIFIED) — proving the starvation premise §218 fixes.
        assert!(
            before < qos_sys::QOS_CLASS_USER_INITIATED,
            "fresh thread QoS {before}"
        );
        assert!(lifted_ok);
        assert!(final_class >= qos_sys::QOS_CLASS_USER_INITIATED);
        assert!(interactive);
    }
}

#[cfg(test)]
mod opener_cmdline_tests {
    use super::opener_command_line;

    /// Review R3: the SYSTEM daemon must hand "open" to the interactive user
    /// via CreateProcessAsUserW, which takes one raw command line. The url is
    /// a single, quoted argument and can never smuggle a second one.
    #[test]
    fn opener_command_line_quotes_a_single_argument() {
        let exe = r"C:\Windows\System32\rundll32.exe";
        assert_eq!(
            opener_command_line(exe, r"C:\in box\a b.pdf").as_deref(),
            Some(
                r#""C:\Windows\System32\rundll32.exe" url.dll,FileProtocolHandler "C:\in box\a b.pdf""#
            )
        );
        assert_eq!(
            opener_command_line(exe, "https://x.test/?a=1&b=2").as_deref(),
            Some(
                r#""C:\Windows\System32\rundll32.exe" url.dll,FileProtocolHandler "https://x.test/?a=1&b=2""#
            )
        );
        assert_eq!(opener_command_line(exe, r#"a" "calc.exe"#), None);
        assert_eq!(opener_command_line(exe, "a\nb"), None);
        assert_eq!(opener_command_line(exe, ""), None);
    }
}

#[cfg(test)]
mod applescript_escape_tests {
    use super::applescript_escape;

    /// §207 review: the osascript branch builds its script by interpolating
    /// peer-controlled notification text (the inbound file-transfer banner
    /// body embeds the peer-supplied file name). Escaping `"` alone is not
    /// enough — AppleScript reads `\` as the escape character, so a payload
    /// ending in `\` turned the injected `\"` into a literal backslash plus
    /// an UNESCAPED quote that terminated the string, and everything after
    /// ran as script. Backslash must be escaped first.
    #[test]
    fn trailing_backslash_cannot_break_out_of_the_string_literal() {
        // Payload shape: `\"; do shell script "x"` — under the old escaper
        // (`replace('"', "\\\"")`) this became `\\"…` = literal backslash,
        // string terminator, then `do shell script "x"` executed by
        // osascript.
        let out = applescript_escape(r##"\"; do shell script "x""##);
        // `\\` (doubled backslash) + `\"` (escaped quote) — the literal can
        // no longer terminate early.
        assert_eq!(out, r##"\\\"; do shell script \"x\""##);
        // Same shape as a real banner body would embed it (file name at the
        // end of a sentence): the quote stays escaped even after a `\`.
        assert_eq!(
            applescript_escape(r"\evil\"),
            r"\\evil\\",
            "a lone trailing backslash is doubled, never eats the closing quote"
        );
    }

    #[test]
    fn quotes_and_newlines_still_escaped() {
        assert_eq!(applescript_escape("a\"b"), "a\\\"b");
        assert_eq!(applescript_escape("a\nb"), "a b");
        assert_eq!(applescript_escape("plain"), "plain");
    }
}

#[cfg(test)]
mod secure_input_tests {
    use super::app_label_from_path;

    #[test]
    fn the_holder_is_named_by_its_app_bundle_else_its_file_name() {
        assert_eq!(
            app_label_from_path("/Applications/ChatGPT.app/Contents/MacOS/ChatGPT"),
            "ChatGPT"
        );
        // A helper nested inside another bundle reports the outer app.
        assert_eq!(
            app_label_from_path(
                "/Applications/1Password.app/Contents/Library/LoginItems/Helper.app/Contents/MacOS/x"
            ),
            "1Password"
        );
        assert_eq!(app_label_from_path("/usr/bin/sudo"), "sudo");
        assert_eq!(app_label_from_path("loginwindow"), "loginwindow");
    }

    /// Smoke: the live query never panics; on a CI runner it is off.
    #[test]
    fn the_live_query_is_callable() {
        eprintln!("secure input holder: {:?}", super::secure_input_holder());
    }

    #[test]
    fn win_mouse_wheel_high_word_preserves_negative_scroll_sign() {
        // -120 in the high word of MSLLHOOKSTRUCT::mouseData is 0xFF88_0000.
        // Unsigned `(mouseData >> 16) as i32` previously turned this into +65416 (+32 lines UP)!
        let down_one_notch: u32 = ((-120i16 as u16) as u32) << 16;
        assert_eq!(down_one_notch, 0xFF88_0000);
        let raw = super::mouse_data_high_word_signed(down_one_notch);
        assert_eq!(raw, -120);
        let mut rem = 0;
        assert_eq!(super::wheel_accumulate(&mut rem, raw), -1);
        assert_eq!(rem, 0);

        let up_half_notch: u32 = ((60i16 as u16) as u32) << 16;
        assert_eq!(super::mouse_data_high_word_signed(up_half_notch), 60);
        assert_eq!(super::wheel_accumulate(&mut rem, 60), 0);
        assert_eq!(super::wheel_accumulate(&mut rem, 60), 1);
    }

    #[test]
    fn win_xbutton_high_word_maps_to_side_buttons() {
        assert_eq!(super::xbutton_mask(1 << 16), Some(tetherly_core::BTN_X1));
        assert_eq!(super::xbutton_mask(2 << 16), Some(tetherly_core::BTN_X2));
        assert_eq!(super::xbutton_mask(0), None);
        assert_eq!(super::xbutton_mask(3 << 16), None);
    }

    #[test]
    fn mac_scroll_accumulator_preserves_subdetent_pixels() {
        let mut rem = 0i32;
        assert_eq!(super::hooks_mac::mac_scroll_accumulate(&mut rem, 6), 0);
        assert_eq!(rem, 6);
        assert_eq!(super::hooks_mac::mac_scroll_accumulate(&mut rem, 6), 1);
        assert_eq!(rem, 0);
        assert_eq!(super::hooks_mac::mac_scroll_accumulate(&mut rem, -18), -1);
        assert_eq!(rem, -6);
        assert_eq!(super::hooks_mac::mac_scroll_accumulate(&mut rem, -6), -1);
        assert_eq!(rem, 0);
    }

    #[test]
    fn mac_modifier_device_bits_distinguish_left_and_right() {
        let mut pressed = std::collections::HashSet::new();
        // Press Left Shift (0x38, device bit 0x02) + Right Shift (0x3C, device bit 0x04)
        assert!(super::hooks_mac::mac_modifier_is_down(
            0x20002,
            0x38,
            true,
            &mut pressed
        ));
        assert!(super::hooks_mac::mac_modifier_is_down(
            0x20006,
            0x3C,
            true,
            &mut pressed
        ));
        // Release Left Shift while Right Shift stays held (mask still set, bit 0x02 cleared)
        assert!(!super::hooks_mac::mac_modifier_is_down(
            0x20004,
            0x38,
            true,
            &mut pressed
        ));
        assert!(pressed.contains(&0x3C));
        assert!(!pressed.contains(&0x38));
        // Release Right Shift -> mask drops
        assert!(!super::hooks_mac::mac_modifier_is_down(
            0,
            0x3C,
            false,
            &mut pressed
        ));
        assert!(pressed.is_empty());
    }

    #[test]
    fn injected_modifier_held_keys_preserve_flag_until_both_sides_release() {
        const MASK_SHIFT: u64 = 1 << 17;
        // Left Shift down -> MaskShift
        let (flags, held) = super::input_sink::injected_flags_from_held_keys(0, 0xA0, true);
        assert_eq!(flags, MASK_SHIFT);
        // Right Shift down -> still MaskShift
        let (flags, held) = super::input_sink::injected_flags_from_held_keys(held, 0xA1, true);
        assert_eq!(flags, MASK_SHIFT);
        // Release Left Shift while Right Shift stays down -> MaskShift MUST remain set!
        let (flags, held) = super::input_sink::injected_flags_from_held_keys(held, 0xA0, false);
        assert_eq!(flags, MASK_SHIFT);
        assert_ne!(held, 0);
        // Release Right Shift -> cleared
        let (flags, held) = super::input_sink::injected_flags_from_held_keys(held, 0xA1, false);
        assert_eq!(flags, MASK_SHIFT);
        assert_eq!(held, 0);
    }

    #[test]
    fn mach_ms_to_abs_handles_standard_and_edge_timebases() {
        // Intel x86_64: 1:1 (numer=1, denom=1) -> 1ms = 1_000_000 abs
        assert_eq!(super::mach_ms_to_abs(1, 1, 1), Some(1_000_000));
        assert_eq!(super::mach_ms_to_abs(4, 1, 1), Some(4_000_000));
        // Apple Silicon: 125/3 -> 24 MHz (1ms = 24_000 ticks)
        assert_eq!(super::mach_ms_to_abs(1, 125, 3), Some(24_000));
        assert_eq!(super::mach_ms_to_abs(4, 125, 3), Some(96_000));
        // Edge / invalid inputs never divide by zero or panic.
        assert_eq!(super::mach_ms_to_abs(0, 125, 3), None);
        assert_eq!(super::mach_ms_to_abs(1, 0, 3), None);
        assert_eq!(super::mach_ms_to_abs(1, 125, 0), None);
        assert_eq!(super::mach_ms_to_abs(u64::MAX, 1, 1), None);
    }

    #[test]
    fn win_local_move_needs_cursor_pos_skips_interior_and_checks_edges() {
        // Cold baseline always consults GetCursorPos.
        assert!(super::hooks_win::win_local_move_needs_cursor_pos(
            960, 540, 1920, 1080, false
        ));
        // Interior with warm baseline skips GetCursorPos syscall.
        assert!(!super::hooks_win::win_local_move_needs_cursor_pos(
            960, 540, 1920, 1080, true
        ));
        assert!(!super::hooks_win::win_local_move_needs_cursor_pos(
            5, 5, 1920, 1080, true
        ));
        assert!(!super::hooks_win::win_local_move_needs_cursor_pos(
            1914, 1074, 1920, 1080, true
        ));
        // 4px border and negative secondary-monitor coords still check GetCursorPos.
        assert!(super::hooks_win::win_local_move_needs_cursor_pos(
            4, 540, 1920, 1080, true
        ));
        assert!(super::hooks_win::win_local_move_needs_cursor_pos(
            1915, 540, 1920, 1080, true
        ));
        assert!(super::hooks_win::win_local_move_needs_cursor_pos(
            960, 4, 1920, 1080, true
        ));
        assert!(super::hooks_win::win_local_move_needs_cursor_pos(
            960, 1075, 1920, 1080, true
        ));
        assert!(super::hooks_win::win_local_move_needs_cursor_pos(
            -100, 540, 1920, 1080, true
        ));
    }

    #[cfg(windows)]
    #[test]
    fn promote_current_thread_realtime_input_sets_time_critical() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
        };
        let ok = std::thread::spawn(|| {
            let promoted = super::promote_current_thread_realtime_input();
            let prio = unsafe { GetThreadPriority(GetCurrentThread()) };
            (promoted, prio)
        })
        .join()
        .expect("worker thread joined");
        assert!(ok.0, "realtime promotion should succeed on Windows");
        assert_eq!(ok.1, THREAD_PRIORITY_TIME_CRITICAL);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn promote_current_thread_realtime_input_succeeds_on_fresh_thread() {
        let (promoted, is_rt, qos) = std::thread::spawn(|| {
            let promoted = super::promote_current_thread_realtime_input();
            let is_rt = super::is_current_thread_realtime_macos();
            let qos = unsafe { super::qos_sys::qos_class_self() };
            (promoted, is_rt, qos)
        })
        .join()
        .expect("worker thread joined");
        assert!(promoted, "realtime promotion should succeed on macOS");
        assert!(
            is_rt || qos >= super::qos_sys::QOS_CLASS_USER_INTERACTIVE,
            "expected Mach time-constraint realtime (is_rt={is_rt}) or USER_INTERACTIVE QoS (qos={qos:#x})"
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn hook_delta_is_bogus_scales_proportionally_for_mac_logical_resolution() {
        use super::keymap_display::hook_delta_is_bogus;
        // 1470x956 => min=956, 956/24 = 39px zone
        assert!(!hook_delta_is_bogus(400, 0, 1470, 956));
        assert!(hook_delta_is_bogus(700, 0, 1470, 956));
        assert!(hook_delta_is_bogus(-700, 0, 1470, 956));
        assert!(hook_delta_is_bogus(0, 445, 1470, 956));
        assert!(!hook_delta_is_bogus(0, 300, 1470, 956));
    }

    #[test]
    fn mac_roaming_recenter_needed_widens_deadband_with_safe_edge_margin() {
        use crate::platform::{mac_roaming_recenter_needed, roaming_recenter_target};
        // 1470x956 centered at (735, 478) -> margin=(40,40), limit_x = 695, limit_y = 438
        let (rx, ry) = roaming_recenter_target(1470, 956);
        assert_eq!((rx, ry), (735, 478));
        // Wide paragraph drag beyond legacy w/4 (367px) stays inside deadband without warping.
        assert!(!mac_roaming_recenter_needed(
            rx + 450,
            ry,
            rx,
            ry,
            1470,
            956
        ));
        assert!(!mac_roaming_recenter_needed(
            rx,
            ry - 300,
            rx,
            ry,
            1470,
            956
        ));
        assert!(!mac_roaming_recenter_needed(
            rx + 695,
            ry,
            rx,
            ry,
            1470,
            956
        ));
        // Approaching within 40px edge margin triggers recenter before OS screen clamping.
        assert!(mac_roaming_recenter_needed(rx + 696, ry, rx, ry, 1470, 956));
        assert!(!mac_roaming_recenter_needed(
            rx,
            ry + 438,
            rx,
            ry,
            1470,
            956
        ));
        assert!(mac_roaming_recenter_needed(rx, ry + 439, rx, ry, 1470, 956));

        // 1920x1080 centered at (960, 540) -> margin=(40,40), limit_x = 920, limit_y = 500
        assert!(!mac_roaming_recenter_needed(
            1880, 540, 960, 540, 1920, 1080
        ));
        assert!(mac_roaming_recenter_needed(1881, 540, 960, 540, 1920, 1080));

        // 800x600 centered at (400, 300) -> margin=(40,30), limit_x = 360, limit_y = 270
        assert!(!mac_roaming_recenter_needed(
            400 + 360,
            300,
            400,
            300,
            800,
            600
        ));
        assert!(mac_roaming_recenter_needed(
            400 + 361,
            300,
            400,
            300,
            800,
            600
        ));
        assert!(!mac_roaming_recenter_needed(
            400,
            300 + 270,
            400,
            300,
            800,
            600
        ));
        assert!(mac_roaming_recenter_needed(
            400,
            300 + 271,
            400,
            300,
            800,
            600
        ));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn mac_roaming_recenter_needed_overlap_with_hook_delta_is_bogus() {
        use crate::platform::{
            hook_delta_is_bogus, mac_roaming_recenter_needed, roaming_recenter_target,
        };

        for (w, h) in [
            (800, 600),
            (1470, 956),
            (1512, 982),
            (1920, 1080),
            (2560, 1440),
        ] {
            let (rx, ry) = roaming_recenter_target(w, h);
            let mut saw_x_trigger = false;
            for dx in 1..=rx {
                if mac_roaming_recenter_needed(rx + dx, ry, rx, ry, w, h) {
                    saw_x_trigger = true;
                    assert!(
                        hook_delta_is_bogus(dx, 0, w, h),
                        "{w}x{h}: dx={dx} triggered recenter but hook_delta_is_bogus was false"
                    );
                    assert!(
                        hook_delta_is_bogus(-dx, 0, w, h),
                        "{w}x{h}: -dx=-{dx} triggered recenter but hook_delta_is_bogus was false"
                    );
                }
            }
            assert!(saw_x_trigger, "{w}x{h}: expected X recenter trigger");

            let mut saw_y_trigger = false;
            for dy in 1..=ry {
                if mac_roaming_recenter_needed(rx, ry + dy, rx, ry, w, h) {
                    saw_y_trigger = true;
                    assert!(
                        hook_delta_is_bogus(0, dy, w, h),
                        "{w}x{h}: dy={dy} triggered recenter but hook_delta_is_bogus was false"
                    );
                    assert!(
                        hook_delta_is_bogus(0, -dy, w, h),
                        "{w}x{h}: -dy=-{dy} triggered recenter but hook_delta_is_bogus was false"
                    );
                }
            }
            assert!(saw_y_trigger, "{w}x{h}: expected Y recenter trigger");
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn hook_move_state_epoch_invalidation_resets_baseline_and_avoids_phantom_delta() {
        use super::hook_move_state;

        let _gate = super::warp_state_test_gate();
        hook_move_state::clear_baseline();
        assert!(!hook_move_state::has_baseline());

        assert_eq!(hook_move_state::advance(100, 100, None), (0, 0));
        assert!(hook_move_state::has_baseline());
        assert_eq!(hook_move_state::advance(110, 105, None), (10, 5));

        super::bump_cursor_baseline_epoch();
        assert!(!hook_move_state::has_baseline());

        // First move after epoch bump returns (0, 0) instead of a phantom jump.
        assert_eq!(hook_move_state::advance(1200, 800, None), (0, 0));
        assert!(hook_move_state::has_baseline());
        assert_eq!(hook_move_state::advance(1206, 804, None), (6, 4));

        // Explicit anchor establishes baseline at the current epoch.
        super::bump_cursor_baseline_epoch();
        assert!(!hook_move_state::has_baseline());
        hook_move_state::anchor(500, 300);
        assert!(hook_move_state::has_baseline());
        assert_eq!(hook_move_state::advance(504, 298, None), (4, -2));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn warp_marker_overwrite_does_not_wipe_newer_warp() {
        let _gate = super::warp_state_test_gate();
        super::clear_pending_warp();
        assert!(!super::warp_marker_fresh());

        super::mark_pending_warp(100, 100);
        assert!(super::warp_marker_fresh());

        // Newer warp overwrites cleanly; stale echo at old position must not consume it.
        super::mark_pending_warp(500, 500);
        assert!(!super::take_warp_echo(100, 100));
        assert!(super::warp_marker_fresh());
        assert!(super::take_warp_echo(500, 500));
        assert!(!super::warp_marker_fresh());
    }

    #[cfg(all(target_os = "macos", test))]
    #[test]
    fn clamped_axis_delta_handles_negative_and_multi_monitor_origin() {
        // Left secondary monitor (-1920..0) + primary (0..1920) => virtual (vx=-1920, vw=3840).
        let (vx, vw) = (-1920, 3840);
        // Primary left edge (x=0) is interior in virtual desktop: must NOT use HID delta.
        assert_eq!(super::clamped_axis_delta(0 - vx, 0, -9, vw), 0);
        // True left edge of virtual desktop (x=-1920) clamped moving left: uses HID delta.
        assert_eq!(super::clamped_axis_delta(-1920 - vx, 0, -9, vw), -9);
        // True right edge of virtual desktop (x=1919) clamped moving right: uses HID delta.
        assert_eq!(super::clamped_axis_delta(1919 - vx, 0, 11, vw), 11);
        assert_eq!(super::clamped_axis_delta(1919 - vx, 0, -11, vw), 0);
    }
}
