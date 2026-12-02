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
pub(super) static PENDING_WARP_X: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(0);
#[cfg(any(windows, target_os = "macos"))]
pub(super) static PENDING_WARP_Y: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(0);
#[cfg(any(windows, target_os = "macos"))]
pub(super) static PENDING_WARP_VALID: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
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
pub(super) static WARP_MARKED_AT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn mark_pending_warp(x: i32, y: i32) {
    use std::sync::atomic::Ordering;
    PENDING_WARP_X.store(x, Ordering::SeqCst);
    PENDING_WARP_Y.store(y, Ordering::SeqCst);
    PENDING_WARP_VALID.store(true, Ordering::SeqCst);
    WARP_MARKED_AT_MS.store(now_mono_ms(), Ordering::SeqCst);
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn now_mono_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// True while the warp marker is still fresh. A
/// marker older than [`WARP_MARKER_MAX_AGE_MS`] is dropped on read: its
/// events never surfaced (lost or tap disabled), so letting the counters hang
/// could swallow a later real event that lands on the warp target.
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn warp_marker_fresh() -> bool {
    use std::sync::atomic::Ordering;
    let marked = WARP_MARKED_AT_MS.load(Ordering::SeqCst);
    if marked == 0 {
        return false;
    }
    now_mono_ms().saturating_sub(marked) <= WARP_MARKER_MAX_AGE_MS
}

/// Returns true when the given hook position is the echo of the pending
/// programmatic warp (and consumes one pending echo slot).
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn take_warp_echo(x: i32, y: i32) -> bool {
    use std::sync::atomic::Ordering;
    if !PENDING_WARP_VALID.load(Ordering::SeqCst) {
        return false;
    }
    // Expired marker: its events never surfaced (tap disabled, events lost,
    // SetCursorPos failed, or the echo eaten by another LL hook). Drop the
    // whole marker instead of letting a stale echo slot eat a future REAL
    // event that happens to land on the warp target.
    if !warp_marker_fresh() {
        PENDING_WARP_VALID.store(false, Ordering::SeqCst);
        return false;
    }
    let wx = PENDING_WARP_X.load(Ordering::SeqCst);
    let wy = PENDING_WARP_Y.load(Ordering::SeqCst);
    if (x - wx).abs() <= 2 && (y - wy).abs() <= 2 {
        PENDING_WARP_VALID.store(false, Ordering::SeqCst);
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
        static LAST_MOVE_POS: std::cell::RefCell<Option<(i32, i32)>> =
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
            LAST_MOVE_POS.with(|p| *p.borrow_mut() = Some((x, y)));
            true
        } else {
            false
        }
    }

    /// Derive the (dx, dy) of a move to (x, y) and advance the baseline to
    /// it. `cur` is the ACTUAL cursor position at hook time (GetCursorPos —
    /// an LL hook runs before the move is applied): `pt` is the system's
    /// proposal = actual + hand delta, so `pt - cur` is the hand's motion
    /// even when the OS clamps the cursor at a screen edge. Differencing
    /// consecutive proposals instead turns a held edge push into a sawtooth
    /// (+3, -1, +2 …; production v0.2.54 reverse lag). Without `cur` the
    /// previous hook position is the baseline (cold start: no motion).
    pub(in crate::platform) fn advance(x: i32, y: i32, cur: Option<(i32, i32)>) -> (i32, i32) {
        LAST_MOVE_POS.with(|p| {
            let mut p = p.borrow_mut();
            let (dx, dy) = match (cur, *p) {
                (Some((cx, cy)), _) => (x - cx, y - cy),
                (None, Some((lx, ly))) => (x - lx, y - ly),
                (None, None) => (0, 0),
            };
            *p = Some((x, y));
            (dx, dy)
        })
    }
}

/// Test-only serialization of the process-global warp marker state. The
/// warp-echo unit tests touch `PENDING_WARP_*` statics that production
/// serializes on the single hook thread; under parallel `cargo test` two
/// such tests can interleave mark/take pairs and steal each other's echo
/// slots (observed once as a flaky `edge_park_recenter` failure). Holding
/// this guard for the duration of each test restores the production
/// single-thread ordering. Compiled only where its callers exist (the
/// macOS-test warp replays); on other targets the caller-less helper would
/// be dead code under `-D warnings`.
#[cfg(all(target_os = "macos", test))]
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

/// Rate limiter shared by the rehide guard and the tap re-enable warning:
/// due when `interval_ms` elapsed since `last_ms`, when it never fired
/// (`last_ms == 0`), or when the clock went backwards.
#[cfg(target_os = "macos")]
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
    if !cursor_owners().holds(CursorHideOwner::Capture) {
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
    mark_pending_warp(x, y);
    unsafe {
        let _ = CGWarpMouseCursorPosition(point);
    }
    // Deskflow PR #10231 alignment:
    // A warp sends no event, so WindowServer and the Dock/Menu Bar keep active hover tracking
    // unless a mouse move event is seen leaving the hot-zone.
    // We post a synthetic MouseMoved event to SessionEventTap (below HIDEventTap so our own
    // tap ignores it) to prompt WindowServer to dismiss hover magnification and release cursor ownership.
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
    enable_background_cursor_ops();
    if !associated {
        // Deskflow OSXScreen::leave (primary):
        // 1. Blank NSCursor before anything moves, then the shield windows
        //    (NSScreenSaverWindowLevel, ignoresMouseEvents: NO) so no app
        //    underneath can restore a cursor shape on hover.
        cursor_shield::set_blank_cursor_now();
        cursor_shield::show_cursor_shields();

        // 2. hideCursor(): the capture owner takes over from an idle hide
        //    without stacking a second system hide.
        let (op, newly_captured) = {
            let mut owners = cursor_owners();
            let newly = !owners.holds(CursorHideOwner::Capture);
            let op = owners.acquire(CursorHideOwner::Capture);
            let _ = owners.release(CursorHideOwner::Idle);
            (op, newly)
        };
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
            let _ = CGSetLocalEventsSuppressionInterval(0.0001);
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
        let (op, was_captured) = {
            let mut owners = cursor_owners();
            let was = owners.holds(CursorHideOwner::Capture);
            let _ = owners.release(CursorHideOwner::Idle);
            (owners.release(CursorHideOwner::Capture), was)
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
    let op = cursor_owners().acquire(CursorHideOwner::Idle);
    apply_cursor_op(op);
}

/// Undo `hide_cursor_until_local_motion` — Deskflow OSXScreen::enter on a
/// secondary screen. Idempotent.
#[cfg(target_os = "macos")]
pub fn reveal_idle_hidden_cursor() {
    let op = cursor_owners().release(CursorHideOwner::Idle);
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

/// v0.2.32: Windows controller cursor hiding (Deskflow
/// `MSWindowsScreen::showCursor(false)` idiom). While this node controls a
/// remote seat the physical cursor is frozen at the recenter point, so
/// without this the hand "roams" the Mac while a Windows arrow sits parked
/// at screen center (production symptom 1, v0.2.31 3-minute test). A
/// process-wide `ShowCursor(FALSE)` only affects windows of the calling
/// thread, so Deskflow replaces every *system* cursor with a blank one
/// via `SetSystemCursor(CopyIcon(blank), OCR_*)` and restores the user's
/// scheme with `SystemParametersInfo(SPI_SETCURSORS)`.
///
/// The id table and the blank planes are plain data kept cross-platform
/// so the unit test pins them on every host; the Win32 calls live in the
/// `#[cfg(windows)]` block below.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod system_cursor {
    /// Every `OCR_*` id `SetSystemCursor` accepts (WinUser.h). Order is
    /// irrelevant; the test asserts uniqueness and coverage.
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
    static HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    #[cfg(windows)]
    static SAVED_CURSORS: std::sync::Mutex<[usize; 14]> = std::sync::Mutex::new([0; 14]);

    /// Replace every system cursor with a blank one. Idempotent: a second
    /// call while hidden is a no-op so a re-arm never leaks cursor handles.
    /// Partial failures are logged and the remaining ids still processed —
    /// a half-hidden scheme is strictly better than a parked arrow.
    ///
    /// Saves `CopyIcon` clones of the live system cursors before replacing
    /// them so `restore(false)` can reinstate the interactive user's custom
    /// cursor size/colour even when the daemon runs as `LocalSystem` (where
    /// `SPI_SETCURSORS` reloads SYSTEM's default HKCU cursor scheme).
    #[cfg(windows)]
    pub fn hide() {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CopyIcon, CreateCursor, DestroyCursor, LoadImageW, SetSystemCursor, IMAGE_CURSOR,
            LR_SHARED,
        };
        if HIDDEN.swap(true, Ordering::SeqCst) {
            return;
        }
        let (and_plane, xor_plane) = blank_cursor_planes();
        // SAFETY: both planes are exactly (32*32/8) bytes as CreateCursor
        // requires for a 32x32 monochrome cursor; a null HINSTANCE is
        // permitted for cursors created from raw planes.
        let blank = unsafe {
            CreateCursor(
                std::ptr::null_mut(),
                0,
                0,
                BLANK_CURSOR_SIZE,
                BLANK_CURSOR_SIZE,
                and_plane.as_ptr().cast(),
                xor_plane.as_ptr().cast(),
            )
        };
        if blank.is_null() {
            HIDDEN.store(false, Ordering::SeqCst);
            tracing::warn!("system_cursor: CreateCursor failed; Windows cursor stays visible");
            return;
        }
        let mut saved_handles = [0usize; 14];
        for (idx, id) in SYSTEM_CURSOR_IDS.iter().copied().enumerate() {
            let shared = unsafe {
                LoadImageW(
                    std::ptr::null_mut(),
                    id as usize as *const u16,
                    IMAGE_CURSOR,
                    0,
                    0,
                    LR_SHARED,
                )
            };
            if !shared.is_null() {
                let backup = unsafe { CopyIcon(shared) };
                if !backup.is_null() {
                    saved_handles[idx] = backup as usize;
                }
            }
        }
        if let Ok(mut guard) = SAVED_CURSORS.lock() {
            for old in guard.iter_mut() {
                if *old != 0 {
                    unsafe { DestroyCursor(*old as *mut _) };
                    *old = 0;
                }
            }
            *guard = saved_handles;
        }
        let mut replaced = 0usize;
        for id in SYSTEM_CURSOR_IDS {
            // SetSystemCursor destroys the handle it is given, so every id
            // needs its own copy of the blank cursor.
            // SAFETY: `blank` is a valid cursor handle owned by this fn.
            let copy = unsafe { CopyIcon(blank) };
            if copy.is_null() {
                tracing::warn!(id, "system_cursor: CopyIcon failed");
                continue;
            }
            // SAFETY: `copy` is a valid cursor handle; ownership transfers
            // to the system on success (and is destroyed on failure too).
            if unsafe { SetSystemCursor(copy, id) } == 0 {
                tracing::warn!(id, "system_cursor: SetSystemCursor failed");
            } else {
                replaced += 1;
            }
        }
        // SAFETY: `blank` was never handed to the system; we still own it.
        unsafe { DestroyCursor(blank) };
        tracing::info!(
            replaced,
            total = SYSTEM_CURSOR_IDS.len(),
            "system_cursor: hidden"
        );
    }

    /// Restore the system cursors (undoes `hide`).
    /// `force` reloads from the registry via `SPI_SETCURSORS` even when this
    /// process never hid the cursor — used once at hook start so a previous
    /// crashed daemon stint can never leave the machine cursorless. When
    /// restoring from an in-process `hide()`, prefers the saved `CopyIcon`
    /// handles so custom user cursor size/colour survive under `LocalSystem`.
    #[cfg(windows)]
    pub fn restore(force: bool) {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DestroyCursor, SetSystemCursor, SystemParametersInfoW, SPI_SETCURSORS,
        };
        let was_hidden = HIDDEN.swap(false, Ordering::SeqCst);
        if !was_hidden && !force {
            return;
        }
        let mut saved = [0usize; 14];
        if let Ok(mut guard) = SAVED_CURSORS.lock() {
            saved = *guard;
            *guard = [0; 14];
        }
        if was_hidden && !force && saved.iter().all(|&h| h != 0) {
            let mut restored_all = true;
            for (idx, id) in SYSTEM_CURSOR_IDS.iter().copied().enumerate() {
                if unsafe { SetSystemCursor(saved[idx] as *mut _, id) } == 0 {
                    restored_all = false;
                }
            }
            if restored_all {
                tracing::info!("system_cursor: restored from saved handles");
                return;
            }
        } else {
            for h in saved {
                if h != 0 {
                    unsafe { DestroyCursor(h as *mut _) };
                }
            }
        }
        // SAFETY: SPI_SETCURSORS takes no parameter block; null + 0 is the
        // documented call shape.
        let ok = unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), 0) };
        if ok == 0 {
            tracing::warn!("system_cursor: SystemParametersInfoW(SPI_SETCURSORS) failed");
        } else {
            tracing::info!(force, "system_cursor: restored");
        }
    }
}

/// Best-effort emergency cursor restoration for shutdown, panic, and Ctrl+C
/// handlers so a terminating controller never strands the local desktop with
/// blank system cursors.
pub fn restore_system_cursor_if_hidden() {
    #[cfg(windows)]
    {
        system_cursor::restore(false);
    }
    #[cfg(target_os = "macos")]
    {
        set_mouse_cursor_associated(true);
    }
}

/// Opt the entire process into Per-Monitor V2 DPI awareness before any window
/// or input hook thread starts, and register a console control handler that
/// restores system cursors on Ctrl+C / console close.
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
            system_cursor::restore(false);
            0
        }
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    }
}
