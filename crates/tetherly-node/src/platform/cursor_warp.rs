// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWarpMouseCursorPosition(new_cursor_position: objc2_core_foundation::CGPoint) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    fn CGSetLocalEventsSuppressionInterval(seconds: f64) -> i32;
    fn CGDisplayHideCursor(display: u32) -> i32;
    fn CGDisplayShowCursor(display: u32) -> i32;
    fn CGCursorIsVisible() -> libc::boolean_t;
    fn _CGSDefaultConnection() -> i32;
    fn CGSSetConnectionProperty(
        cid: i32,
        target_cid: i32,
        key: *const std::ffi::c_void,
        val: *const std::ffi::c_void,
    ) -> i32;
}

/// Who wants the macOS cursor hidden. Deskflow's OSXScreen keeps a single
/// `m_cursorHidden`; Tetherly has two reasons to hide (seat capture while
/// this Mac controls a peer, idle after the controller left this target),
/// so both map onto one system hide/show transition here.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CursorHideOwner {
    Capture,
    Idle,
}

/// The system call a transition requires.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CursorOp {
    Hide,
    Show,
    None,
}

/// Deskflow `m_cursorHidden` generalized to two owners: the first owner
/// issues the one CGDisplayHideCursor, the last one to leave issues the one
/// CGDisplayShowCursor. The WindowServer hide count therefore never exceeds
/// one from this process, whatever order the owners come and go in.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeskflowCursorOwners {
    capture: bool,
    idle: bool,
}

#[cfg(any(target_os = "macos", test))]
impl DeskflowCursorOwners {
    pub(crate) fn hidden(&self) -> bool {
        self.capture || self.idle
    }

    pub(crate) fn holds(&self, owner: CursorHideOwner) -> bool {
        match owner {
            CursorHideOwner::Capture => self.capture,
            CursorHideOwner::Idle => self.idle,
        }
    }

    fn slot(&mut self, owner: CursorHideOwner) -> &mut bool {
        match owner {
            CursorHideOwner::Capture => &mut self.capture,
            CursorHideOwner::Idle => &mut self.idle,
        }
    }

    pub(crate) fn acquire(&mut self, owner: CursorHideOwner) -> CursorOp {
        let was_hidden = self.hidden();
        *self.slot(owner) = true;
        if was_hidden {
            CursorOp::None
        } else {
            CursorOp::Hide
        }
    }

    pub(crate) fn release(&mut self, owner: CursorHideOwner) -> CursorOp {
        let was_hidden = self.hidden();
        *self.slot(owner) = false;
        if was_hidden && !self.hidden() {
            CursorOp::Show
        } else {
            CursorOp::None
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) static CURSOR_OWNERS: std::sync::Mutex<DeskflowCursorOwners> =
    std::sync::Mutex::new(DeskflowCursorOwners {
        capture: false,
        idle: false,
    });

#[cfg(target_os = "macos")]
static IDLE_CURSOR_HIDDEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "macos")]
pub(super) fn cursor_owners() -> std::sync::MutexGuard<'static, DeskflowCursorOwners> {
    CURSOR_OWNERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// --- Programmatic warp echo suppression (Deskflow OSXScreen warp handling) ---
//
// A programmatic cursor warp (park / rescue / seat return) can surface as a
// synthetic MouseMoved event in the capture hook, carrying the full warp
// displacement as its delta. Feeding that echo into the roaming engine
// displaces the remote cursor away from the proportional edge-entry point
// (towards wherever the warp parked it) and races with real user input as
// occasional drift. Each warp registers its target here; the hook drops the
// first event that lands on it before the engine ever sees it.
// (Hook platforms only: Linux has no capture hooks and never warps.)
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default)]
struct WarpMarker {
    valid: bool,
    x: i32,
    y: i32,
    marked_at_ms: u64,
    gen: u64,
}

#[cfg(any(windows, target_os = "macos"))]
static PENDING_WARP: std::sync::Mutex<WarpMarker> = std::sync::Mutex::new(WarpMarker {
    valid: false,
    x: 0,
    y: 0,
    marked_at_ms: 0,
    gen: 0,
});

#[cfg(any(windows, target_os = "macos"))]
fn lock_pending_warp() -> std::sync::MutexGuard<'static, WarpMarker> {
    PENDING_WARP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// §231: one echo slot on every platform. The macOS tap used to keep two
// echo slots (Root-fix E3) and zero the deltas of the next four events
// (Root-fix F) because it consumed CGEvent HID deltas, which span the warp
// teleport. It now derives deltas from consecutive hook POSITIONS anchored
// at the warp target (Windows parity, `hook_move_state`): a second event at
// the anchor has a zero position delta by construction, and the next real
// event measures genuine hand motion — so per-batch roaming recenters no
// longer eat the hand's motion and the counters are gone.
// Time bound for the warp marker (both platforms). If the post-warp events
// never surface (tap disabled by timeout, events lost, SetCursorPos failed,
// or the echo consumed by another window's LL hook), the marker would
// otherwise stay armed forever and swallow a future REAL event that happens
// to land on the warp target — with per-batch roaming recenters, the target
// is screen center, where the roaming hand is most of the time. The marker
// expires after this window; a warp that delivered no echo within it is
// indistinguishable from a warp that delivered it.
#[cfg(any(windows, target_os = "macos"))]
pub(super) const WARP_MARKER_MAX_AGE_MS: u64 = 250;

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn mark_pending_warp(x: i32, y: i32) {
    let mut w = lock_pending_warp();
    w.valid = true;
    w.x = x;
    w.y = y;
    w.marked_at_ms = now_mono_ms();
    w.gen = w.gen.wrapping_add(1);
}

#[cfg(all(any(windows, target_os = "macos"), test))]
pub(super) fn clear_pending_warp() {
    let mut w = lock_pending_warp();
    w.valid = false;
    w.marked_at_ms = 0;
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn now_mono_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let origin = EPOCH.get_or_init(std::time::Instant::now);
    origin.elapsed().as_millis() as u64 + 1
}

/// True while a pending warp marker is valid and still fresh. A
/// marker older than [`WARP_MARKER_MAX_AGE_MS`] is dropped on read: its
/// events never surfaced (lost or tap disabled), so letting the counters hang
/// could swallow a later real event that lands on the warp target.
#[cfg(any(windows, target_os = "macos"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn warp_marker_fresh() -> bool {
    let mut w = lock_pending_warp();
    if !w.valid || w.marked_at_ms == 0 {
        return false;
    }
    if now_mono_ms().saturating_sub(w.marked_at_ms) <= WARP_MARKER_MAX_AGE_MS {
        true
    } else {
        w.valid = false;
        false
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn warp_marker_fresh() -> bool {
    false
}

/// Returns true when the given hook position is the echo of the pending
/// programmatic warp (and consumes one pending echo slot).
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn take_warp_echo(x: i32, y: i32) -> bool {
    let mut w = lock_pending_warp();
    if !w.valid {
        return false;
    }
    // Expired marker: its events never surfaced (tap disabled, events lost,
    // SetCursorPos failed, or the echo eaten by another LL hook). Drop the
    // whole marker instead of letting a stale echo slot eat a future REAL
    // event that happens to land on the warp target.
    if w.marked_at_ms == 0 || now_mono_ms().saturating_sub(w.marked_at_ms) > WARP_MARKER_MAX_AGE_MS
    {
        w.valid = false;
        return false;
    }
    if (x - w.x).abs() <= 2 && (y - w.y).abs() <= 2 {
        w.valid = false;
        return true;
    }
    false
}

// Delta baseline of the capture hooks. Windows LL hooks deliver cursor
// position only (see `mouse_proc`); since §231 the macOS tap also derives
// its deltas from positions (CGEvent HID deltas span warp teleports).
// Thread-local: each platform delivers every hook event on one dedicated
// thread (LL hook thread / tap runloop thread).
#[cfg(any(windows, target_os = "macos"))]
pub(super) mod hook_move_state {
    thread_local! {
        static LAST_MOVE_STATE: std::cell::RefCell<Option<(i32, i32, u64)>> =
            const { std::cell::RefCell::new(None) };
    }

    /// One WM_MOUSEMOVE through the warp-echo gate. Returns true when the
    /// event is the echo of a pending programmatic warp and was swallowed;
    /// the delta baseline is ANCHORED at the echo position (the warp target)
    /// with it — Deskflow PRE_WARP `saveMousePosition` alignment. The next
    /// real motion is then measured from wherever the cursor actually is, so
    /// per-batch roaming recenters never lose motion; the pre-warp in-flight
    /// hazard of the anchored baseline is covered by `hook_delta_is_bogus`.
    pub(in crate::platform) fn take_warp_echo_reset_baseline(x: i32, y: i32) -> bool {
        if super::take_warp_echo(x, y) {
            let cur_epoch = super::super::keymap_display::cursor_baseline_epoch();
            LAST_MOVE_STATE.with(|p| *p.borrow_mut() = Some((x, y, cur_epoch)));
            true
        } else {
            false
        }
    }

    /// Recovery for macOS where `CGWarpMouseCursorPosition` often warps silently
    /// without injecting a synthetic `MouseMoved` echo into `HIDEventTap`.
    /// When the user moves during/right after a large warp (`|wx - lx| > 32` or
    /// `|wy - ly| > 32`), the next real event lands near `(wx, wy)` rather than
    /// on it; this consumes the pending warp, re-anchors `LAST_MOVE_STATE` at
    /// `(x, y)`, and returns the hand displacement from the warp target
    /// `(x - wx, y - wy)` instead of a spurious teleport delta from `(lx, ly)`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(in crate::platform) fn consume_silent_warp_delta(x: i32, y: i32) -> Option<(i32, i32)> {
        let snap = {
            let mut w = super::lock_pending_warp();
            if !w.valid {
                return None;
            }
            if w.marked_at_ms == 0
                || super::now_mono_ms().saturating_sub(w.marked_at_ms)
                    > super::WARP_MARKER_MAX_AGE_MS
            {
                w.valid = false;
                return None;
            }
            *w
        };
        let cur_epoch = super::super::keymap_display::cursor_baseline_epoch();
        let delta = LAST_MOVE_STATE.with(|p| {
            let mut state = p.borrow_mut();
            let (lx, ly, _) = (*state)?;
            let warp_jump_x = (snap.x - lx).abs();
            let warp_jump_y = (snap.y - ly).abs();
            if warp_jump_x <= 32 && warp_jump_y <= 32 {
                return None;
            }
            let dx_warp = x - snap.x;
            let dy_warp = y - snap.y;
            let dx_last = x - lx;
            let dy_last = y - ly;
            let dist_warp = dx_warp.abs().saturating_add(dy_warp.abs());
            let dist_last = dx_last.abs().saturating_add(dy_last.abs());
            if dx_warp.abs() <= 160
                && dy_warp.abs() <= 160
                && dist_warp < dist_last
                && (dx_last.abs() >= warp_jump_x / 2 || dy_last.abs() >= warp_jump_y / 2)
            {
                *state = Some((x, y, cur_epoch));
                Some((dx_warp, dy_warp))
            } else {
                None
            }
        });
        if delta.is_some() {
            let mut w = super::lock_pending_warp();
            if w.valid && w.gen == snap.gen {
                w.valid = false;
            }
        }
        delta
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(in crate::platform) fn has_baseline() -> bool {
        let cur_epoch = super::super::keymap_display::cursor_baseline_epoch();
        LAST_MOVE_STATE.with(|p| matches!(*p.borrow(), Some((_, _, ep)) if ep == cur_epoch))
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(in crate::platform) fn clear_baseline() {
        LAST_MOVE_STATE.with(|p| *p.borrow_mut() = None);
    }

    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(in crate::platform) fn anchor(x: i32, y: i32) {
        let cur_epoch = super::super::keymap_display::cursor_baseline_epoch();
        LAST_MOVE_STATE.with(|p| *p.borrow_mut() = Some((x, y, cur_epoch)));
    }

    /// Derive the (dx, dy) of a move to (x, y) and advance the baseline to
    /// it. `cur` is the ACTUAL cursor position at hook time (GetCursorPos —
    /// an LL hook runs before the move is applied): `pt` is the system's
    /// proposal = actual + hand delta, so `pt - cur` is the hand's motion
    /// even when the OS clamps the cursor at a screen edge. Differencing
    /// consecutive proposals instead turns a held edge push into a sawtooth
    /// (+3, -1, +2 …; production v0.2.54 reverse lag). Without `cur` the
    /// previous hook position is the baseline (cold start or invalidated
    /// epoch: no motion).
    pub(in crate::platform) fn advance(x: i32, y: i32, cur: Option<(i32, i32)>) -> (i32, i32) {
        let cur_epoch = super::super::keymap_display::cursor_baseline_epoch();
        LAST_MOVE_STATE.with(|p| {
            let mut p = p.borrow_mut();
            let valid_prev = p.and_then(|(lx, ly, ep)| (ep == cur_epoch).then_some((lx, ly)));
            let (dx, dy) = match (cur, valid_prev) {
                (Some((cx, cy)), _) => (x - cx, y - cy),
                (None, Some((lx, ly))) => (x - lx, y - ly),
                (None, None) => (0, 0),
            };
            *p = Some((x, y, cur_epoch));
            (dx, dy)
        })
    }
}

/// Test-only serialization of the process-global warp marker state. The
/// warp-echo unit tests touch `PENDING_WARP` that production
/// serializes on the single hook thread; under parallel `cargo test` two
/// such tests can interleave mark/take pairs and steal each other's echo
/// slots (observed once as a flaky `edge_park_recenter` failure). Holding
/// this guard for the duration of each test restores the production
/// single-thread ordering. Compiled only where its callers exist (the
/// macOS-test warp replays); on other targets the caller-less helper would
/// be dead code under `-D warnings`.
#[cfg(all(any(windows, target_os = "macos"), test))]
pub(super) fn warp_state_test_gate() -> std::sync::MutexGuard<'static, ()> {
    static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// §231: one axis of the macOS tap's Move delta. The position delta (hook
/// position minus the anchored baseline) is authoritative — it is immune to
/// the post-warp teleport that contaminates CGEvent HID deltas. It is zero,
/// though, once WindowServer clamps the cursor at a screen boundary, and the
/// Local-seat fast-push crossing needs the hand's into-edge motion there.
/// So only when the axis sits ON a boundary, did not move, and the HID
/// delta points INTO that boundary does the HID delta stand in.
#[cfg(target_os = "macos")]
pub(super) fn clamped_axis_delta(pos: i32, pos_delta: i32, hid_delta: i32, extent: i32) -> i32 {
    if pos_delta != 0 || hid_delta == 0 || extent <= 0 {
        return pos_delta;
    }
    let at_low = pos <= 0 && hid_delta < 0;
    let at_high = pos >= extent - 1 && hid_delta > 0;
    if at_low || at_high {
        hid_delta
    } else {
        pos_delta
    }
}

/// Rate limiter shared by the rehide guard, tap re-enable log, and slow SendInput warning:
/// due when `interval_ms` elapsed since `last_ms`, when it never fired
/// (`last_ms == 0`), or when the clock went backwards.
#[cfg(any(windows, target_os = "macos"))]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(super) fn due_after(now_ms: u64, last_ms: u64, interval_ms: u64) -> bool {
    last_ms == 0 || now_ms < last_ms || now_ms - last_ms >= interval_ms
}

#[cfg(target_os = "macos")]
pub(super) static REHIDE_CHECKED_AT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "macos")]
pub(super) static REHIDE_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// §231 rehide guard, called by the capture worker while roaming Remote.
/// WindowServer drops the capture hide on a Space/display switch (the
/// production "two cursors moving at once" report): while the Capture owner
/// holds the hide and the system says the pointer is visible again, cycle a
/// count-neutral show/hide pair and re-blank the NSCursor. Checked at most
/// every 500 ms. Returns the running rehide count when it acted.
#[cfg(target_os = "macos")]
pub fn maybe_rehide_captured_cursor() -> Option<u64> {
    use std::sync::atomic::Ordering;
    let now = now_mono_ms();
    let last = REHIDE_CHECKED_AT_MS.load(Ordering::Relaxed);
    if !due_after(now, last, 500) {
        return None;
    }
    REHIDE_CHECKED_AT_MS.store(now, Ordering::Relaxed);
    let owners = cursor_owners();
    if !owners.holds(CursorHideOwner::Capture) {
        return None;
    }
    // SAFETY: plain CoreGraphics cursor queries/ops on the main display.
    let visible = unsafe { CGCursorIsVisible() != 0 };
    if !visible {
        return None;
    }
    enable_background_cursor_ops();
    unsafe {
        let main = objc2_core_graphics::CGMainDisplayID();
        let _ = CGDisplayShowCursor(main);
        let _ = CGDisplayHideCursor(main);
    }
    cursor_shield::set_blank_cursor_now();
    let n = REHIDE_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::info!(count = n, "capture cursor visible while roaming; rehid");
    Some(n)
}

#[cfg(not(target_os = "macos"))]
pub fn maybe_rehide_captured_cursor() -> Option<u64> {
    None
}

#[cfg(target_os = "macos")]
pub(super) static TAP_REENABLE_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "macos")]
pub(super) static TAP_REENABLE_WARNED_AT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(target_os = "macos")]
pub fn warp_mouse_position(x: i32, y: i32) {
    let point = objc2_core_foundation::CGPoint {
        x: x as f64,
        y: y as f64,
    };
    super::keymap_display::bump_cursor_baseline_epoch();
    mark_pending_warp(x, y);
    unsafe {
        let _ = CGWarpMouseCursorPosition(point);
    }
}

/// One-shot park warp when entering a Remote seat: on macOS also posts a
/// single synthetic `SessionEventTap` `MouseMoved` event so WindowServer/Dock
/// dismisses hover magnification without flooding `SessionEventTap` during
/// high-Hz roaming recenters.
pub fn warp_mouse_position_dismiss_hover(x: i32, y: i32) {
    warp_mouse_position(x, y);
    #[cfg(target_os = "macos")]
    {
        let point = objc2_core_foundation::CGPoint {
            x: x as f64,
            y: y as f64,
        };
        if let Some(event) = objc2_core_graphics::CGEvent::new_mouse_event(
            None,
            objc2_core_graphics::CGEventType::MouseMoved,
            point,
            objc2_core_graphics::CGMouseButton::Left,
        ) {
            objc2_core_graphics::CGEvent::post(
                objc2_core_graphics::CGEventTapLocation::SessionEventTap,
                Some(&event),
            );
        }
    }
}

/// Deskflow OSXScreen::leave & OSXScreen::enter alignment: set
/// "SetsCursorInBackground" on the CGS connection so WindowServer honors
/// cursor operations even when Tetherly is a background accessory process.
#[cfg(target_os = "macos")]
pub(super) fn enable_background_cursor_ops() {
    unsafe {
        if let Ok(key_cstr) = std::ffi::CString::new("SetsCursorInBackground") {
            let key = super::hooks_mac::CFStringCreateWithCString(
                std::ptr::null(),
                key_cstr.as_ptr(),
                0, // kCFStringEncodingMacRoman
            );
            let cid = _CGSDefaultConnection();
            let _ = CGSSetConnectionProperty(cid, cid, key, super::hooks_mac::kCFBooleanTrue);
            if !key.is_null() {
                super::hooks_mac::CFRelease(key);
            }
        }
    }
}

/// Deskflow OSXScreen::showCursor: background property, ONE
/// CGDisplayShowCursor on the main display (the display argument is ignored
/// by WindowServer, so a per-display loop would add one count per display),
/// then CGAssociateMouseAndMouseCursorPosition(true) — Deskflow: "appears to
/// fix mouse randomly not showing/hiding bug" — then a visibility log only:
/// CGCursorIsVisible is unreliable, so nothing is decided from it.
#[cfg(target_os = "macos")]
pub(super) fn deskflow_show_cursor() {
    enable_background_cursor_ops();
    unsafe {
        let err = CGDisplayShowCursor(objc2_core_graphics::CGMainDisplayID());
        if err != 0 {
            tracing::warn!(err, "deskflow show cursor: CGDisplayShowCursor failed");
        }
        let _ = CGAssociateMouseAndMouseCursorPosition(true);
    }
    deskflow_log_cursor_visibility("show");
}

/// Deskflow OSXScreen::hideCursor (same shape as `deskflow_show_cursor`).
#[cfg(target_os = "macos")]
pub(super) fn deskflow_hide_cursor() {
    enable_background_cursor_ops();
    unsafe {
        let err = CGDisplayHideCursor(objc2_core_graphics::CGMainDisplayID());
        if err != 0 {
            tracing::warn!(err, "deskflow hide cursor: CGDisplayHideCursor failed");
        }
        let _ = CGAssociateMouseAndMouseCursorPosition(true);
    }
    deskflow_log_cursor_visibility("hide");
}

/// Deskflow OSXScreen::logCursorVisibility.
#[cfg(target_os = "macos")]
pub(super) fn deskflow_log_cursor_visibility(op: &str) {
    let visible = unsafe { CGCursorIsVisible() != 0 };
    if visible == (op == "hide") {
        tracing::debug!(
            op,
            visible,
            "deskflow cursor visibility disagrees (CGCursorIsVisible is unreliable)"
        );
    }
}

#[cfg(target_os = "macos")]
pub(super) fn apply_cursor_op(op: CursorOp) {
    match op {
        CursorOp::Hide => deskflow_hide_cursor(),
        CursorOp::Show => deskflow_show_cursor(),
        CursorOp::None => {}
    }
}

#[cfg(target_os = "macos")]
pub fn set_mouse_cursor_associated(associated: bool) {
    let mut owners = cursor_owners();
    enable_background_cursor_ops();
    if !associated {
        // Deskflow OSXScreen::leave (primary):
        // 1. Show the shield windows (NSPanel at NSScreenSaverWindowLevel,
        //    ignoresMouseEvents: NO) and blank NSCursor so no app
        //    underneath can restore a cursor shape on hover.
        cursor_shield::show_cursor_shields();
        cursor_shield::set_blank_cursor_now();

        // 2. hideCursor(): the capture owner takes over from an idle hide
        //    without stacking a second system hide.
        let newly_captured = !owners.holds(CursorHideOwner::Capture);
        let op = owners.acquire(CursorHideOwner::Capture);
        let _ = owners.release(CursorHideOwner::Idle);
        IDLE_CURSOR_HIDDEN.store(false, std::sync::atomic::Ordering::Release);
        apply_cursor_op(op);
        if newly_captured {
            cursor_shield::hide_appkit_cursor();
        }

        unsafe {
            // 3. avoidHesitatingCursor(). §231: the hardware mouse stays
            //    ASSOCIATED with the (hidden) cursor. Dissociation was never
            //    honored on the production Mac (the hidden cursor tracked
            //    the hand during Remote and surfaced as a second pointer
            //    after a Space switch); the tap now measures position deltas
            //    and the capture worker recenters per batch, Windows-style,
            //    which requires the cursor to follow the hand.
            let _ = CGSetLocalEventsSuppressionInterval(0.0);
            let _ = CGAssociateMouseAndMouseCursorPosition(true);

            // 4. Rehide guard: if WindowServer still draws the pointer,
            //    cycle a count-neutral show/hide pair once.
            if CGCursorIsVisible() != 0 {
                let main = objc2_core_graphics::CGMainDisplayID();
                let _ = CGDisplayShowCursor(main);
                let _ = CGDisplayHideCursor(main);
            }
        }
    } else {
        // Deskflow OSXScreen::enter (primary):
        // 1. Remove the shields, restoring native hover and input.
        cursor_shield::hide_cursor_shields();

        // 2. showCursor() once both owners are gone.
        let was_hidden = owners.hidden();
        let was_captured = owners.holds(CursorHideOwner::Capture);
        let _ = owners.release(CursorHideOwner::Idle);
        let _ = owners.release(CursorHideOwner::Capture);
        IDLE_CURSOR_HIDDEN.store(false, std::sync::atomic::Ordering::Release);
        let op = if was_hidden && !owners.hidden() {
            CursorOp::Show
        } else {
            CursorOp::None
        };
        apply_cursor_op(op);
        if was_captured {
            cursor_shield::unhide_appkit_cursor();
        }
        // v0.2.37: undo the shield's blank NSCursor as well.
        cursor_shield::set_arrow_cursor_now();

        // 3. Re-associate (showCursor already did when it ran) and reset
        //    the suppression interval.
        unsafe {
            let _ = CGAssociateMouseAndMouseCursorPosition(true);
            let _ = CGSetLocalEventsSuppressionInterval(0.0);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_mouse_cursor_associated(_associated: bool) {}

/// v0.2.34: hide the macOS cursor until the next physical mouse event
/// (revealed by the event tap) or the next controller Enter — Deskflow
/// OSXScreen::leave on a secondary screen. No system call while the seat
/// capture already holds the cursor hidden.
#[cfg(target_os = "macos")]
pub fn hide_cursor_until_local_motion() {
    let mut owners = cursor_owners();
    let op = owners.acquire(CursorHideOwner::Idle);
    IDLE_CURSOR_HIDDEN.store(true, std::sync::atomic::Ordering::Release);
    apply_cursor_op(op);
}

/// Undo `hide_cursor_until_local_motion` — Deskflow OSXScreen::enter on a
/// secondary screen. Idempotent; lock-free fast path when not idle-hidden.
#[cfg(target_os = "macos")]
pub fn reveal_idle_hidden_cursor() {
    if !IDLE_CURSOR_HIDDEN.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut owners = cursor_owners();
    if !IDLE_CURSOR_HIDDEN.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let op = owners.release(CursorHideOwner::Idle);
    IDLE_CURSOR_HIDDEN.store(false, std::sync::atomic::Ordering::Release);
    apply_cursor_op(op);
}

/// v0.2.39 diagnostics: `(visible, capture_hidden, idle_hidden)` — the
/// system's own cursor visibility next to both of this node's hide owners,
/// so a cursor that enters invisible is attributable from the trace.
#[cfg(target_os = "macos")]
pub fn cursor_visibility_state() -> (bool, bool, bool) {
    let visible = unsafe { CGCursorIsVisible() != 0 };
    let owners = *cursor_owners();
    (
        visible,
        owners.holds(CursorHideOwner::Capture),
        owners.holds(CursorHideOwner::Idle),
    )
}

#[cfg(not(target_os = "macos"))]
pub fn cursor_visibility_state() -> (bool, bool, bool) {
    (true, false, false)
}

#[cfg(not(target_os = "macos"))]
pub fn hide_cursor_until_local_motion() {}

#[cfg(not(target_os = "macos"))]
pub fn reveal_idle_hidden_cursor() {}

/// v0.2.37: force the system arrow image (macOS: undo a blank NSCursor left
/// by a cursor shield). No-op elsewhere.
pub fn restore_arrow_cursor() {
    cursor_shield::set_arrow_cursor_now();
}

#[cfg(windows)]
pub fn warp_mouse_position(x: i32, y: i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos;
    super::keymap_display::bump_cursor_baseline_epoch();
    mark_pending_warp(x, y);
    unsafe {
        let _ = SetCursorPos(x, y);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn warp_mouse_position(_x: i32, _y: i32) {}

/// Per-batch roaming recenter target (Deskflow MSWindowsComputer
/// alignment): while roaming the Remote seat on the Windows hook-diff
/// pipeline, the runtime pulls the physical cursor back to screen center
/// after every consumed motion batch (Deskflow: `onMouseMove` warps to
/// `m_xCenter`/`m_yCenter` after every secondary motion). The delta chain
/// — anchored at the warp target by the echo gate (`hook_move_state`) —
/// then always measures genuine hand motion from center and can never
/// saturate at a screen boundary: the Windows hand and the Mac cursor own
/// independent positions, exactly as in Deskflow.
///
/// Pure geometry; callers own the seat check and the actual warp.
pub(crate) fn roaming_recenter_target(width: i32, height: i32) -> (i32, i32) {
    ((width.max(1)) / 2, (height.max(1)) / 2)
}

/// Whether macOS roaming capture should recenter the hidden cursor toward
/// `(rx, ry)` on a `(w, h)` display. Uses a widened deadband (keeping a
/// bounded edge margin of `24..=40` px from screen borders) so long
/// paragraph drags rarely trigger mid-drag `CGWarpMouseCursorPosition` warps
/// while staying strictly outside `hook_delta_is_bogus`'s bogus zone.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn mac_roaming_recenter_needed(
    x: i32,
    y: i32,
    rx: i32,
    ry: i32,
    w: i32,
    h: i32,
) -> bool {
    let half_w = (w.max(1) / 2).max(1);
    let half_h = (h.max(1) / 2).max(1);
    let margin_x = (half_w / 10).clamp(24, 40).min(half_w.saturating_sub(1));
    let margin_y = (half_h / 10).clamp(24, 40).min(half_h.saturating_sub(1));
    let limit_x = (half_w - margin_x).max(w / 4);
    let limit_y = (half_h - margin_y).max(h / 4);
    (x - rx).abs() > limit_x || (y - ry).abs() > limit_y
}

/// Returns whether the Windows shield window (`TetherlyCursorShield`) should
/// be visible on screen given the roam hide state and active `drag-probe`
/// suppression count.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) fn shield_should_be_visible(want_hidden: bool, probe_suppress_count: usize) -> bool {
    want_hidden && probe_suppress_count == 0
}

/// v0.2.32 -> v0.4.7: Windows controller cursor hiding without mutating global
/// `OCR_*` handles or calling `SPI_SETCURSORS` under `LocalSystem`.
///
/// Historically Tetherly replaced the 14 global `OCR_*` cursors via
/// `SetSystemCursor(CopyIcon(blank), id)` and called `SPI_SETCURSORS` on startup
/// (`force = true`). Inside the `SYSTEM` daemon that loaded `HKU\.DEFAULT`
/// pointers (`32x32` default + monochrome `IBeam`) over the interactive user's
/// custom large / Ease-of-Access pointers (`CursorBaseSize`, `*_eoa.cur`), and
/// `CopyIcon` stripped multi-DPI frames / `.ani` animation on every roam.
///
/// Instead, the capture hook thread owns a borderless, transparent (`LWA_ALPHA =
/// 1`), non-activating topmost shield window (`TetherlyCursorShield`) whose class
/// `hCursor` is a single local transparent `HCURSOR`. Showing it covers the
/// virtual desktop while `MOUSE_RELAY` already swallows physical pointer/key
/// input — local cursors and OS settings remain 100% untouched, and any process
/// exit automatically tears down the window.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod system_cursor {
    /// Every `OCR_*` id kept for cross-platform table invariants.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const SYSTEM_CURSOR_IDS: [u32; 14] = [
        32512, // OCR_NORMAL
        32513, // OCR_IBEAM
        32514, // OCR_WAIT
        32515, // OCR_CROSS
        32516, // OCR_UP
        32642, // OCR_SIZENWSE
        32643, // OCR_SIZENESW
        32644, // OCR_SIZEWE
        32645, // OCR_SIZENS
        32646, // OCR_SIZEALL
        32648, // OCR_NO
        32649, // OCR_HAND
        32650, // OCR_APPSTARTING
        32651, // OCR_HELP
    ];

    /// Blank cursor edge in pixels (monochrome `CreateCursor`).
    pub const BLANK_CURSOR_SIZE: i32 = 32;

    /// Monochrome cursor planes for a fully transparent cursor: AND mask
    /// all ones (keep the screen), XOR plane all zeros (draw nothing).
    pub fn blank_cursor_planes() -> (Vec<u8>, Vec<u8>) {
        let bytes = (BLANK_CURSOR_SIZE * BLANK_CURSOR_SIZE / 8) as usize;
        (vec![0xFF; bytes], vec![0x00; bytes])
    }

    #[cfg(windows)]
    pub(in crate::platform) const WM_SHIELD_SYNC: u32 = 0x8000 + 10; // WM_APP + 10

    #[cfg(windows)]
    static WANT_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    #[cfg(windows)]
    static PROBE_SUPPRESS_COUNT: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    #[cfg(windows)]
    static SHIELD_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    #[cfg(windows)]
    static SHIELD_THREAD_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    #[cfg(windows)]
    static BLANK_HCURSOR: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    #[cfg(windows)]
    unsafe extern "system" fn shield_wnd_proc(
        hwnd: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        wparam: windows_sys::Win32::Foundation::WPARAM,
        lparam: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::LRESULT {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            const WM_DISPLAYCHANGE: u32 = 0x007E;
            const WM_DPICHANGED: u32 = 0x02E0;
            use std::sync::atomic::Ordering;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                DefWindowProcW, SetCursor, HTCLIENT, MA_NOACTIVATE, WM_ERASEBKGND,
                WM_MOUSEACTIVATE, WM_NCHITTEST, WM_SETCURSOR,
            };
            match msg {
                WM_NCHITTEST => HTCLIENT as isize,
                WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
                WM_ERASEBKGND => 1,
                WM_SETCURSOR => {
                    let h = BLANK_HCURSOR.load(Ordering::SeqCst);
                    if h != 0 {
                        SetCursor(h as *mut _);
                    }
                    1
                }
                WM_DISPLAYCHANGE | WM_DPICHANGED => {
                    super::refresh_win_hook_screen_size();
                    if WANT_HIDDEN.load(Ordering::SeqCst) {
                        sync_shield_window_on_hook_thread(hwnd);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_SHIELD_SYNC => {
                    sync_shield_window_on_hook_thread(hwnd);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }))
        .unwrap_or(0)
    }

    #[cfg(windows)]
    unsafe fn sync_shield_window_on_hook_thread(hwnd: windows_sys::Win32::Foundation::HWND) {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetCursorPos, GetSystemMetrics, IsWindowVisible, PostMessageW, SetCursor, SetWindowPos,
            ShowWindow, WindowFromPoint, HTCLIENT, HWND_TOPMOST, SM_CXVIRTUALSCREEN,
            SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
            SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOSENDCHANGING, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
            WM_MOUSEMOVE, WM_SETCURSOR,
        };

        let show = super::shield_should_be_visible(
            WANT_HIDDEN.load(Ordering::SeqCst),
            PROBE_SUPPRESS_COUNT.load(Ordering::SeqCst),
        );
        if show {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                vx,
                vy,
                vw,
                vh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOCOPYBITS | SWP_NOSENDCHANGING,
            );
            let h = BLANK_HCURSOR.load(Ordering::SeqCst);
            if h != 0 {
                SetCursor(h as *mut _);
            }
        } else if IsWindowVisible(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_HIDE);
            // Release DWM's full-virtual-desktop redirection backing store while local.
            let _ = SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                1,
                1,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSENDCHANGING,
            );
            // Force the underlying window under the cursor to repaint its native
            // cursor immediately without injecting any synthetic mouse move.
            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt) != 0 {
                let under = WindowFromPoint(pt);
                if !under.is_null() && under != hwnd {
                    let lp = (HTCLIENT as isize) | ((WM_MOUSEMOVE as isize) << 16);
                    let _ = PostMessageW(under, WM_SETCURSOR, under as usize, lp);
                }
            }
        }
    }

    /// Create the hook-thread-owned transparent shield window before the hook
    /// message loop starts. Returns its `HWND` as `isize` (0 on failure).
    #[cfg(windows)]
    pub(in crate::platform) unsafe fn create_shield_window() -> isize {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateCursor, CreateWindowExW, DestroyCursor, RegisterClassW,
            SetLayeredWindowAttributes, UnregisterClassW, LWA_ALPHA, WNDCLASSW, WS_EX_LAYERED,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        };

        #[link(name = "kernel32")]
        extern "system" {
            fn GetModuleHandleW(lpModuleName: *const u16) -> *mut core::ffi::c_void;
        }

        let (and_plane, xor_plane) = blank_cursor_planes();
        let blank = CreateCursor(
            std::ptr::null_mut(),
            0,
            0,
            BLANK_CURSOR_SIZE,
            BLANK_CURSOR_SIZE,
            and_plane.as_ptr().cast(),
            xor_plane.as_ptr().cast(),
        );
        if blank.is_null() {
            tracing::warn!("system_cursor: CreateCursor failed; shield disabled");
            return 0;
        }
        let h_inst = GetModuleHandleW(std::ptr::null());
        let class_name: Vec<u16> = "TetherlyCursorShield\0".encode_utf16().collect();
        let title: [u16; 1] = [0];
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(shield_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: h_inst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            h_inst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            tracing::warn!("system_cursor: CreateWindowExW shield failed");
            let _ = UnregisterClassW(class_name.as_ptr(), h_inst);
            let _ = DestroyCursor(blank);
            return 0;
        }
        // Alpha 1: visually invisible yet still hit-tested by Win32 cursor routing.
        let _ = SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
        BLANK_HCURSOR.store(blank as isize, Ordering::SeqCst);
        SHIELD_THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
        SHIELD_HWND.store(hwnd as isize, Ordering::SeqCst);
        hwnd as isize
    }

    /// Tear down the hook-thread-owned shield window and its blank `HCURSOR`.
    #[cfg(windows)]
    pub(in crate::platform) unsafe fn destroy_shield_window() {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DestroyCursor, DestroyWindow, UnregisterClassW,
        };

        #[link(name = "kernel32")]
        extern "system" {
            fn GetModuleHandleW(lpModuleName: *const u16) -> *mut core::ffi::c_void;
        }

        WANT_HIDDEN.store(false, Ordering::SeqCst);
        PROBE_SUPPRESS_COUNT.store(0, Ordering::SeqCst);
        SHIELD_THREAD_ID.store(0, Ordering::SeqCst);
        let hwnd = SHIELD_HWND.swap(0, Ordering::SeqCst);
        if hwnd != 0 {
            let _ = DestroyWindow(hwnd as *mut _);
        }
        let class_name: Vec<u16> = "TetherlyCursorShield\0".encode_utf16().collect();
        let _ = UnregisterClassW(class_name.as_ptr(), GetModuleHandleW(std::ptr::null()));
        let blank = BLANK_HCURSOR.swap(0, Ordering::SeqCst);
        if blank != 0 {
            let _ = DestroyCursor(blank as *mut _);
        }
    }

    #[cfg(windows)]
    fn request_shield_sync(synchronous: bool) {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            PostMessageW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_NORMAL,
        };

        let hwnd = SHIELD_HWND.load(Ordering::SeqCst);
        if hwnd == 0 {
            return;
        }
        unsafe {
            if synchronous && GetCurrentThreadId() == SHIELD_THREAD_ID.load(Ordering::SeqCst) {
                sync_shield_window_on_hook_thread(hwnd as *mut _);
                return;
            }
            if synchronous {
                let mut res: usize = 0;
                if SendMessageTimeoutW(
                    hwnd as *mut _,
                    WM_SHIELD_SYNC,
                    0,
                    0,
                    SMTO_NORMAL | SMTO_ABORTIFHUNG,
                    150,
                    &mut res,
                ) == 0
                {
                    let _ = PostMessageW(hwnd as *mut _, WM_SHIELD_SYNC, 0, 0);
                }
            } else {
                let _ = PostMessageW(hwnd as *mut _, WM_SHIELD_SYNC, 0, 0);
            }
        }
    }

    /// Returns `true` when the Windows hook-thread shield HWND is created.
    pub fn shield_window_ready() -> bool {
        #[cfg(windows)]
        {
            SHIELD_HWND.load(std::sync::atomic::Ordering::SeqCst) != 0
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Show the transparent cursor shield across the virtual desktop. Idempotent.
    #[cfg(windows)]
    pub fn hide() {
        use std::sync::atomic::Ordering;
        if !WANT_HIDDEN.swap(true, Ordering::SeqCst) {
            tracing::debug!("system_cursor: shield shown");
            request_shield_sync(true);
        }
    }

    /// Hide the transparent cursor shield and hand cursor ownership back to
    /// the desktop windows. When `force` is true, syncs even if `WANT_HIDDEN`
    /// was already false.
    #[cfg(windows)]
    pub fn restore(force: bool) {
        use std::sync::atomic::Ordering;
        if WANT_HIDDEN.swap(false, Ordering::SeqCst) || force {
            tracing::debug!("system_cursor: shield hidden");
            request_shield_sync(true);
        }
    }

    /// Non-blocking restore for `WH_KEYBOARD_LL` callbacks, console control
    /// handlers, and shutdown paths so callers never block on window sync.
    #[cfg(windows)]
    pub fn restore_async() {
        use std::sync::atomic::Ordering;
        if WANT_HIDDEN.swap(false, Ordering::SeqCst) {
            request_shield_sync(false);
        }
    }

    /// Temporarily hides `TetherlyCursorShield` while Windows `drag-probe`
    /// runs its own Medium-IL `IDropTarget` window so Explorer `DoDragDrop`
    /// hits the probe unobstructed; automatically re-arms on drop.
    #[cfg(windows)]
    pub(crate) struct DragProbeSuppressionGuard;

    #[cfg(windows)]
    impl DragProbeSuppressionGuard {
        pub(crate) fn new() -> Self {
            use std::sync::atomic::Ordering;
            PROBE_SUPPRESS_COUNT.fetch_add(1, Ordering::SeqCst);
            request_shield_sync(true);
            Self
        }
    }

    #[cfg(windows)]
    impl Drop for DragProbeSuppressionGuard {
        fn drop(&mut self) {
            use std::sync::atomic::Ordering;
            if PROBE_SUPPRESS_COUNT.fetch_sub(1, Ordering::SeqCst) == 1 {
                request_shield_sync(false);
            }
        }
    }
}

/// Best-effort emergency cursor restoration for shutdown, panic, and Ctrl+C
/// handlers so a terminating controller never leaves a stale shield visible.
pub fn restore_system_cursor_if_hidden() {
    #[cfg(windows)]
    {
        system_cursor::restore_async();
    }
    #[cfg(target_os = "macos")]
    {
        set_mouse_cursor_associated(true);
    }
}

/// Opt the entire process into Per-Monitor V2 DPI awareness before any window
/// or input hook thread starts, and register a console control handler that
/// hides any active cursor shield on Ctrl+C / console close.
///
/// Without process-wide DPI awareness on Windows, `GetCursorPos`,
/// `SetCursorPos`, and `GetSystemMetrics` run in virtualized 96-DPI coordinates
/// (e.g. 1707x1067 on a 2560x1600 @ 150% display) while `WH_MOUSE_LL` delivers
/// physical coordinates (`MSLLHOOKSTRUCT.pt`), corrupting `pt - cur` deltas on
/// scaled monitors.
pub fn init_process_dpi_awareness() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            DPI_AWARENESS_CONTEXT_SYSTEM_AWARE,
        };
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0 {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }
        unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> i32 {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                system_cursor::restore_async();
            }));
            0
        }
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    }
}

/// Interactive console-user helper (`tetherly --internal-restore-user-cursors`):
/// re-applies `HKCU\Control Panel\Cursors` (including `CursorBaseSize` via
/// Windows' `0x2029` cursor-size reload + `SPI_SETCURSORS`) strictly using
/// `SPIF_SENDCHANGE` without modifying any registry keys. Refuses to run when
/// the current token is `NT AUTHORITY\SYSTEM`.
#[cfg(windows)]
pub fn run_restore_user_cursors_helper() -> i32 {
    if crate::cred::process_runs_as_local_system() {
        return 2;
    }
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPIF_SENDCHANGE, SPI_SETCURSORS,
    };
    const SPI_SETCURSORSIZE: u32 = 0x2029;

    unsafe {
        let subkey: Vec<u16> = "Control Panel\\Cursors\0".encode_utf16().collect();
        let val_name: Vec<u16> = "CursorBaseSize\0".encode_utf16().collect();
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey)
            == ERROR_SUCCESS
        {
            let mut reg_type: u32 = 0;
            let mut base_size: u32 = 0;
            let mut data_len: u32 = std::mem::size_of::<u32>() as u32;
            let rc = RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                std::ptr::null_mut(),
                &mut reg_type,
                &mut base_size as *mut u32 as *mut u8,
                &mut data_len,
            );
            let _ = RegCloseKey(hkey);
            if rc == ERROR_SUCCESS && reg_type == REG_DWORD && (16..=256).contains(&base_size) {
                let _ = SystemParametersInfoW(
                    SPI_SETCURSORSIZE,
                    0,
                    base_size as usize as *mut core::ffi::c_void,
                    SPIF_SENDCHANGE,
                );
            }
        }
        if SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), SPIF_SENDCHANGE) != 0 {
            0
        } else {
            1
        }
    }
}

#[cfg(not(windows))]
pub fn run_restore_user_cursors_helper() -> i32 {
    0
}

/// One-time post-upgrade healer for Windows hosts previously touched by legacy
/// `SYSTEM` `SPI_SETCURSORS` / `SetSystemCursor`. Runs in the active console
/// user's session so `HKCU\Control Panel\Cursors` (large / Ease-of-Access
/// pointers) is reloaded cleanly once per `data_dir`.
#[cfg(windows)]
pub fn heal_user_cursor_scheme_once(data_dir: &std::path::Path) {
    let marker = data_dir.join("cursor_scheme_healed_v1");
    if marker.exists() {
        return;
    }
    let exit_code = if crate::cred::process_runs_as_local_system() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let cmd_line = format!("\"{}\" --internal-restore-user-cursors", exe.display());
        let Ok(child) = super::spawn_as_console_user(&exe.to_string_lossy(), &cmd_line, &[]) else {
            tracing::debug!("cursor scheme heal deferred: no interactive console user yet");
            return;
        };
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        unsafe {
            let wait = WaitForSingleObject(child.process, 3_000);
            let mut exit: u32 = 1;
            if wait == WAIT_OBJECT_0 {
                let _ = GetExitCodeProcess(child.process, &mut exit);
            }
            let _ = CloseHandle(child.thread);
            let _ = CloseHandle(child.process);
            exit as i32
        }
    } else {
        run_restore_user_cursors_helper()
    };
    if exit_code == 0 {
        let _ = std::fs::write(&marker, b"ok\n");
        tracing::info!(
            "healed interactive user cursor scheme after legacy SetSystemCursor upgrade"
        );
    } else {
        tracing::warn!(
            exit_code,
            "interactive user cursor scheme heal did not succeed"
        );
    }
}

#[cfg(not(windows))]
pub fn heal_user_cursor_scheme_once(_data_dir: &std::path::Path) {}
