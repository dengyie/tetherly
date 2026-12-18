// SPDX-License-Identifier: Apache-2.0 OR MIT
#[cfg(any(windows, target_os = "macos"))]
use super::*;

// ---------------------------------------------------------------------------
// SystemInputSink — real key/mouse injection (controlled side of 45719)
// ---------------------------------------------------------------------------

/// Target monitor rect `(left, top, width, height)` in virtual screen
/// coordinates for multi-monitor remote desktop sessions (`None` = roaming
/// primary-monitor behavior).
static TARGET_MONITOR_RECT: std::sync::Mutex<Option<(i32, i32, u32, u32)>> =
    std::sync::Mutex::new(None);
static HAS_TARGET_MONITOR_RECT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Map normalized `0..=10000` coordinates within `mon = (ox, oy, mw, mh)` to
/// virtual desktop pixel coordinates `(px, py)`.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn monitor_norm_to_pixel(
    norm_x: i32,
    norm_y: i32,
    mon: (i32, i32, u32, u32),
) -> (i32, i32) {
    let (ox, oy, mw, mh) = mon;
    let w = mw.max(1) as i64;
    let h = mh.max(1) as i64;
    let su = tetherly_core::SCREEN_UNITS as i64;
    let nx = norm_x.clamp(0, tetherly_core::SCREEN_UNITS) as i64;
    let ny = norm_y.clamp(0, tetherly_core::SCREEN_UNITS) as i64;
    let px = ox as i64 + (nx * (w - 1) + su / 2) / su;
    let py = oy as i64 + (ny * (h - 1) + su / 2) / su;
    (px as i32, py as i32)
}

/// Map normalized `0..=10000` coordinates inside target monitor `mon = (ox, oy, mw, mh)`
/// into Windows `0..=65535` virtual-desktop normalized space relative to
/// `virt_origin_size = (SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN)`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn map_monitor_norm_to_virtual_desktop(
    norm_x: i32,
    norm_y: i32,
    mon: (i32, i32, u32, u32),
    virt_origin_size: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (px, py) = monitor_norm_to_pixel(norm_x, norm_y, mon);
    let (vx, vy, vw, vh) = virt_origin_size;
    let span_x = (vw.max(1) - 1).max(1) as i64;
    let span_y = (vh.max(1) - 1).max(1) as i64;
    let abs_x = (((px as i64 - vx as i64) * 65_535 + span_x / 2) / span_x).clamp(0, 65_535);
    let abs_y = (((py as i64 - vy as i64) * 65_535 + span_y / 2) / span_y).clamp(0, 65_535);
    (abs_x as i32, abs_y as i32)
}

static INPUT_INJECT_LAST_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static INPUT_INJECT_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static INPUT_INJECT_COALESCED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub static INPUT_INJECT_DEGRADED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

type InputDegradedCallback = std::sync::Arc<dyn Fn(bool) + Send + Sync>;

static INPUT_DEGRADED_CB: std::sync::Mutex<Option<InputDegradedCallback>> =
    std::sync::Mutex::new(None);

/// Latest and peak OS input-injection latencies (`SendInput` on Windows) in microseconds.
pub fn input_inject_latency_us() -> (u64, u64) {
    use std::sync::atomic::Ordering;
    (
        INPUT_INJECT_LAST_US.load(Ordering::Relaxed),
        INPUT_INJECT_MAX_US.load(Ordering::Relaxed),
    )
}

/// Number of `Move` operations coalesced inside the OS input-injection queue.
pub fn input_inject_coalesced() -> u64 {
    INPUT_INJECT_COALESCED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether Windows `SendInput` move injection is currently in degraded fallback mode.
pub fn input_inject_degraded() -> bool {
    INPUT_INJECT_DEGRADED.load(std::sync::atomic::Ordering::Acquire)
}

/// Register or replace a callback notified when Windows input-injection degraded state flips.
/// Callable on all OSes (no-op trigger on non-Windows).
pub fn set_input_degraded_callback(cb: std::sync::Arc<dyn Fn(bool) + Send + Sync>) {
    let mut guard = INPUT_DEGRADED_CB
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(cb);
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) fn notify_input_degraded_changed(degraded: bool) {
    INPUT_INJECT_DEGRADED.store(degraded, std::sync::atomic::Ordering::Release);
    let cb = INPUT_DEGRADED_CB
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(cb) = cb {
        cb(degraded);
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const WIN_INJECT_QUEUE_CAP: usize = 1024;

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const WIN_SENDINPUT_DEGRADED_SINGLE_US: u64 = 80_000;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const WIN_SENDINPUT_DEGRADED_STREAK_US: u64 = 40_000;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const WIN_SENDINPUT_DEGRADED_STREAK_COUNT: u8 = 2;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const WIN_SENDINPUT_RECOVER_US: u64 = 15_000;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const WIN_SENDINPUT_RECOVER_STREAK: u8 = 3;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const WIN_SENDINPUT_PROBE_BACKOFF_MS: [u64; 5] = [5_000, 10_000, 20_000, 30_000, 60_000];
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) const WIN_SENDINPUT_HEALTHY_RESET_MS: u64 = 60_000;

/// Method chosen for a Windows absolute pointer move.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WinMoveMethod {
    SendInput,
    SetCursorPos,
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn drag_uses_set_cursor_pos_from_val(val: Option<&str>) -> bool {
    matches!(
        val.map(str::trim),
        Some(v) if v == "1" || v.eq_ignore_ascii_case("true")
    )
}

/// Adaptive move-injection policy for Windows `WinInjectDispatcher`.
///
/// While healthy, `SendInput` handles all moves. When slow third-party
/// `WH_MOUSE_LL` hooks stall `SendInput`, it switches free-cursor moves
/// (`buttons_down == 0` and not during active drag unless
/// `TETHERLY_WIN_DRAG_SET_CURSOR_POS=1|true`) to `SetCursorPos` while probing
/// free hover moves with exponential backoff and a 3-move recovery hysteresis.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
pub(super) struct WinMoveInjectionPolicy {
    degraded: bool,
    slow_streak: u8,
    recover_streak: u8,
    probe_stage: u8,
    last_sendinput_ms: u64,
    healthy_since_ms: u64,
    drag_uses_set_cursor_pos: bool,
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
impl Default for WinMoveInjectionPolicy {
    fn default() -> Self {
        Self::with_drag_uses_set_cursor_pos(false)
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
impl WinMoveInjectionPolicy {
    pub(super) fn from_env() -> Self {
        let val = std::env::var("TETHERLY_WIN_DRAG_SET_CURSOR_POS").ok();
        Self::with_drag_uses_set_cursor_pos(drag_uses_set_cursor_pos_from_val(val.as_deref()))
    }

    pub(super) fn with_drag_uses_set_cursor_pos(drag_uses_set_cursor_pos: bool) -> Self {
        Self {
            degraded: false,
            slow_streak: 0,
            recover_streak: 0,
            probe_stage: 0,
            last_sendinput_ms: 0,
            healthy_since_ms: 0,
            drag_uses_set_cursor_pos,
        }
    }

    pub(super) fn is_degraded(&self) -> bool {
        self.degraded
    }

    pub(super) fn probe_interval_ms(&self) -> u64 {
        let idx = (self.probe_stage as usize).min(WIN_SENDINPUT_PROBE_BACKOFF_MS.len() - 1);
        WIN_SENDINPUT_PROBE_BACKOFF_MS[idx]
    }

    pub(super) fn choose(
        &self,
        buttons_down: u8,
        paired_with_button: bool,
        now_ms: u64,
    ) -> WinMoveMethod {
        if !self.degraded {
            return WinMoveMethod::SendInput;
        }
        if buttons_down != 0 {
            return if self.drag_uses_set_cursor_pos {
                WinMoveMethod::SetCursorPos
            } else {
                WinMoveMethod::SendInput
            };
        }
        if paired_with_button {
            return WinMoveMethod::SetCursorPos;
        }
        if self.recover_streak > 0 {
            return WinMoveMethod::SendInput;
        }
        let interval_ms = self.probe_interval_ms();
        if self.last_sendinput_ms == 0
            || now_ms < self.last_sendinput_ms
            || now_ms.saturating_sub(self.last_sendinput_ms) >= interval_ms
        {
            WinMoveMethod::SendInput
        } else {
            WinMoveMethod::SetCursorPos
        }
    }

    fn maybe_reset_probe_stage(&mut self, now_ms: u64) {
        if self.healthy_since_ms != 0
            && now_ms >= self.healthy_since_ms
            && now_ms.saturating_sub(self.healthy_since_ms) >= WIN_SENDINPUT_HEALTHY_RESET_MS
        {
            self.probe_stage = 0;
            self.healthy_since_ms = 0;
        }
    }

    fn advance_probe_stage(&mut self) {
        let max_stage = (WIN_SENDINPUT_PROBE_BACKOFF_MS.len() - 1) as u8;
        self.probe_stage = self.probe_stage.saturating_add(1).min(max_stage);
    }

    fn enter_degraded(&mut self, now_ms: u64) -> Option<bool> {
        if self.healthy_since_ms != 0
            && now_ms >= self.healthy_since_ms
            && now_ms.saturating_sub(self.healthy_since_ms) < WIN_SENDINPUT_HEALTHY_RESET_MS
        {
            self.advance_probe_stage();
        }
        self.degraded = true;
        self.slow_streak = 0;
        self.recover_streak = 0;
        Some(true)
    }

    fn record_healthy_sendinput(&mut self, elapsed_us: u64, now_ms: u64) -> Option<bool> {
        self.maybe_reset_probe_stage(now_ms);
        if elapsed_us >= WIN_SENDINPUT_DEGRADED_SINGLE_US {
            return self.enter_degraded(now_ms);
        }
        if elapsed_us >= WIN_SENDINPUT_DEGRADED_STREAK_US {
            self.slow_streak = self.slow_streak.saturating_add(1);
            if self.slow_streak >= WIN_SENDINPUT_DEGRADED_STREAK_COUNT {
                return self.enter_degraded(now_ms);
            }
        } else {
            self.slow_streak = 0;
        }
        None
    }

    /// Record completion of a standalone `SendInput` move injection and return `Some(true)` on
    /// healthy -> degraded transition or `Some(false)` on degraded -> healthy recovery.
    pub(super) fn record_sendinput_move(&mut self, elapsed_us: u64, now_ms: u64) -> Option<bool> {
        self.last_sendinput_ms = now_ms;
        if !self.degraded {
            return self.record_healthy_sendinput(elapsed_us, now_ms);
        }
        if elapsed_us <= WIN_SENDINPUT_RECOVER_US {
            self.recover_streak = self.recover_streak.saturating_add(1);
            if self.recover_streak >= WIN_SENDINPUT_RECOVER_STREAK {
                self.degraded = false;
                self.slow_streak = 0;
                self.recover_streak = 0;
                self.healthy_since_ms = now_ms;
                return Some(false);
            }
        } else {
            self.recover_streak = 0;
            self.advance_probe_stage();
        }
        None
    }

    /// Record completion of non-move mouse `SendInput` (`button_down`, `button_up`,
    /// `move_button_*`, `wheel`) so stalls immediately enter `degraded` and reset recovery.
    pub(super) fn record_sendinput_other(&mut self, elapsed_us: u64, now_ms: u64) -> Option<bool> {
        if !self.degraded {
            self.last_sendinput_ms = now_ms;
            return self.record_healthy_sendinput(elapsed_us, now_ms);
        }
        if elapsed_us > WIN_SENDINPUT_RECOVER_US {
            self.last_sendinput_ms = now_ms;
            self.recover_streak = 0;
            self.advance_probe_stage();
        }
        None
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WinMoveDispatchPlan {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) normal_method: WinMoveMethod,
    pub(super) method: WinMoveMethod,
    pub(super) skip_move: bool,
    pub(super) forced_wake_only_while_degraded: bool,
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn plan_win_move_dispatch(
    policy: &WinMoveInjectionPolicy,
    prev_buttons_down: u8,
    has_paired_btn: bool,
    now_ms: u64,
    is_dup: bool,
    wake_needed: bool,
) -> WinMoveDispatchPlan {
    let normal_method = policy.choose(prev_buttons_down, has_paired_btn, now_ms);
    let method = if wake_needed {
        WinMoveMethod::SendInput
    } else {
        normal_method
    };
    let skip_move = is_dup && !wake_needed;
    let forced_wake_only_while_degraded = wake_needed
        && policy.is_degraded()
        && !has_paired_btn
        && (is_dup || normal_method == WinMoveMethod::SetCursorPos);
    WinMoveDispatchPlan {
        normal_method,
        method,
        skip_move,
        forced_wake_only_while_degraded,
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WinSendInputTelemetryKind {
    None,
    Move,
    Other,
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn classify_win_sendinput_telemetry(
    full_batch_sent: bool,
    standalone_move: bool,
    is_mouse_other: bool,
    forced_wake_only_while_degraded: bool,
    elapsed_us: u64,
) -> WinSendInputTelemetryKind {
    if !full_batch_sent {
        return WinSendInputTelemetryKind::None;
    }
    if standalone_move {
        if forced_wake_only_while_degraded && elapsed_us > WIN_SENDINPUT_RECOVER_US {
            return WinSendInputTelemetryKind::None;
        }
        return WinSendInputTelemetryKind::Move;
    }
    if is_mouse_other {
        return WinSendInputTelemetryKind::Other;
    }
    WinSendInputTelemetryKind::None
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InjectOp {
    Move { x: i32, y: i32 },
    Button { mask: u8, down: bool },
    Wheel { dx: i16, dy: i16 },
    Key { code: u16, down: bool, mods: u8 },
    Unicode { codepoint: u32 },
    SetTargetMonitorRect(Option<(i32, i32, u32, u32)>),
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
impl InjectOp {
    fn kind_name(&self) -> &'static str {
        match self {
            Self::Move { .. } => "move",
            Self::Button { down: true, .. } => "button_down",
            Self::Button { down: false, .. } => "button_up",
            Self::Wheel { .. } => "wheel",
            Self::Key { down: true, .. } => "key_down",
            Self::Key { down: false, .. } => "key_up",
            Self::Unicode { .. } => "unicode",
            Self::SetTargetMonitorRect(_) => "set_target_monitor_rect",
        }
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) struct InjectQueue {
    ops: std::collections::VecDeque<InjectOp>,
    coalesced_moves: u64,
    coalesced_wheels: u64,
    cap: usize,
    move_reset: bool,
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
impl InjectQueue {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Self {
            ops: std::collections::VecDeque::with_capacity(cap.min(256)),
            coalesced_moves: 0,
            coalesced_wheels: 0,
            cap: cap.max(1),
            move_reset: false,
        }
    }

    pub(super) fn push(&mut self, op: InjectOp) -> u64 {
        if let InjectOp::Move { x, y } = op {
            if let Some(InjectOp::Move { x: bx, y: by }) = self.ops.back_mut() {
                *bx = x;
                *by = y;
                self.coalesced_moves += 1;
                return 1;
            }
            if self.ops.len() >= self.cap {
                self.coalesced_moves += 1;
                return 1;
            }
            self.ops.push_back(op);
            return 0;
        }
        if let InjectOp::Wheel { dx, dy } = op {
            if dx == 0 && dy == 0 {
                return 0;
            }
            if let Some(InjectOp::Wheel { dx: bdx, dy: bdy }) = self.ops.back_mut() {
                *bdx = bdx.saturating_add(dx);
                *bdy = bdy.saturating_add(dy);
                if *bdx == 0 && *bdy == 0 {
                    self.ops.pop_back();
                }
                self.coalesced_wheels += 1;
                return 0;
            }
            let mut evicted_move = 0u64;
            if self.ops.len() >= self.cap {
                if let Some(pos) = self
                    .ops
                    .iter()
                    .position(|queued| matches!(queued, InjectOp::Move { .. }))
                {
                    self.ops.remove(pos);
                    self.coalesced_moves += 1;
                    evicted_move = 1;
                } else if let Some(pos) = self
                    .ops
                    .iter()
                    .position(|queued| matches!(queued, InjectOp::Wheel { .. }))
                {
                    self.ops.remove(pos);
                    self.coalesced_wheels += 1;
                } else {
                    self.coalesced_wheels += 1;
                    return 0;
                }
            }
            self.ops.push_back(op);
            return evicted_move;
        }
        let mut evicted_move = 0u64;
        if self.ops.len() >= self.cap {
            if let Some(pos) = self
                .ops
                .iter()
                .position(|queued| matches!(queued, InjectOp::Move { .. }))
            {
                self.ops.remove(pos);
                self.coalesced_moves += 1;
                evicted_move = 1;
            } else if let Some(pos) = self
                .ops
                .iter()
                .position(|queued| matches!(queued, InjectOp::Wheel { .. }))
            {
                self.ops.remove(pos);
                self.coalesced_wheels += 1;
            } else if let Some(pos) = self.ops.iter().position(|queued| {
                !matches!(
                    queued,
                    InjectOp::Button { down: false, .. } | InjectOp::Key { down: false, .. }
                )
            }) {
                self.ops.remove(pos);
            } else {
                self.ops.pop_front();
            }
        }
        self.ops.push_back(op);
        evicted_move
    }

    pub(super) fn pop(&mut self) -> Option<InjectOp> {
        self.ops.pop_front()
    }

    pub(super) fn pop_if_button(&mut self) -> Option<(u8, bool)> {
        if matches!(self.ops.front(), Some(InjectOp::Button { .. })) {
            if let Some(InjectOp::Button { mask, down }) = self.ops.pop_front() {
                return Some((mask, down));
            }
        }
        None
    }

    /// Pop consecutive `Key` events whose virtual-key codes are not yet present in the
    /// batch (up to `max_batch`), allowing modifier+key chords and multi-key releases to
    /// submit in a single `SendInput` without collapsing same-VK press/release taps.
    pub(super) fn pop_key_batch(
        &mut self,
        first: (u16, bool, u8),
        max_batch: usize,
    ) -> Vec<(u16, bool, u8)> {
        let limit = max_batch.max(1);
        let mut batch = Vec::with_capacity(limit.min(8));
        batch.push(first);
        while batch.len() < limit {
            let Some(InjectOp::Key { code, .. }) = self.ops.front() else {
                break;
            };
            if batch.iter().any(|(c, _, _)| *c == *code) {
                break;
            }
            let Some(InjectOp::Key { code, down, mods }) = self.ops.pop_front() else {
                break;
            };
            batch.push((code, down, mods));
        }
        batch
    }

    /// Discard pending `Move` and `Wheel` operations while keeping discrete
    /// `Button`, `Key`, `Unicode`, and `SetTargetMonitorRect` events in FIFO order.
    pub(super) fn discard_queued_moves_and_wheels(&mut self) -> u64 {
        let mut discarded_moves = 0u64;
        let mut discarded_wheels = 0u64;
        self.ops.retain(|op| match op {
            InjectOp::Move { .. } => {
                discarded_moves += 1;
                false
            }
            InjectOp::Wheel { .. } => {
                discarded_wheels += 1;
                false
            }
            _ => true,
        });
        self.coalesced_moves += discarded_moves;
        self.coalesced_wheels += discarded_wheels;
        self.move_reset = true;
        discarded_moves
    }

    pub(super) fn take_move_reset(&mut self) -> bool {
        std::mem::take(&mut self.move_reset)
    }

    pub(super) fn len(&self) -> usize {
        self.ops.len()
    }
}

/// Convert `TIN1` screen units (0..=1000, tenths of a percent) to the absolute
/// coordinates `SendInput` expects (0..=65535 across the primary monitor).
#[cfg(windows)]
#[allow(dead_code)]
pub(super) fn units_to_abs(v: i32) -> i32 {
    v.clamp(0, tetherly_core::SCREEN_UNITS) * 65_535 / tetherly_core::SCREEN_UNITS
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn pixel_to_abs(px: i32, extent: i32) -> i32 {
    if extent <= 1 {
        return 0;
    }
    let max_px = (extent - 1) as i64;
    let clamped = (px as i64).clamp(0, max_px);
    ((clamped * 65_535 + max_px / 2) / max_px) as i32
}

/// Real injection for the controlled side. `move_abs` receives TIN1 screen
/// units and maps them onto this machine's primary monitor (or the active
/// target monitor rect during a remote desktop session); `key` codes are
/// Win32 virtual-key codes (SSOT §9.5). `mods` is informational: modifier
/// keys arrive as their own key events.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemInputSink;

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_move_target_from_bounds(
    x: i32,
    y: i32,
    active_rect: Option<(i32, i32, u32, u32)>,
    primary: (i32, i32),
    virt: (i32, i32, i32, i32),
) -> (bool, i32, i32, i32, i32) {
    if let Some(mon) = active_rect {
        let (px, py) = monitor_norm_to_pixel(x, y, mon);
        let (abs_x, abs_y) = map_monitor_norm_to_virtual_desktop(x, y, mon, virt);
        (true, px, py, abs_x, abs_y)
    } else {
        let (pw, ph) = primary;
        let (vx, vy, vw, vh) = virt;
        if vx != 0 || vy != 0 || vw != pw || vh != ph {
            let mon = (vx, vy, vw.max(1) as u32, vh.max(1) as u32);
            let (px, py) = monitor_norm_to_pixel(x, y, mon);
            let (abs_x, abs_y) = map_monitor_norm_to_virtual_desktop(x, y, mon, (vx, vy, vw, vh));
            (true, px, py, abs_x, abs_y)
        } else {
            // Round to nearest: must mirror the controller engine's rounded
            // norm/denorm, else each round trip truncates in one direction and
            // repeated crossings walk the cursor (production bug).
            let su = tetherly_core::SCREEN_UNITS as i64;
            let px = ((x.clamp(0, tetherly_core::SCREEN_UNITS) as i64
                * (pw.saturating_sub(1) as i64)
                + su / 2)
                / su) as i32;
            let py = ((y.clamp(0, tetherly_core::SCREEN_UNITS) as i64
                * (ph.saturating_sub(1) as i64)
                + su / 2)
                / su) as i32;
            let abs_x = pixel_to_abs(px, pw);
            let abs_y = pixel_to_abs(py, ph);
            (false, px, py, abs_x, abs_y)
        }
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(super) fn win_wake_nudge_abs(
    px: i32,
    py: i32,
    abs_x: i32,
    abs_y: i32,
    is_virt: bool,
    active_rect: Option<(i32, i32, u32, u32)>,
    primary: (i32, i32),
    virt: (i32, i32, i32, i32),
) -> Option<(i32, i32)> {
    let (min_x, max_x, min_y, max_y) = if let Some((ox, oy, mw, mh)) = active_rect {
        (
            ox,
            ox.saturating_add(mw.max(1) as i32 - 1),
            oy,
            oy.saturating_add(mh.max(1) as i32 - 1),
        )
    } else if is_virt {
        let (vx, vy, vw, vh) = virt;
        (
            vx,
            vx.saturating_add(vw.max(1) - 1),
            vy,
            vy.saturating_add(vh.max(1) - 1),
        )
    } else {
        let (pw, ph) = primary;
        (0, pw.max(1) - 1, 0, ph.max(1) - 1)
    };
    let (nudge_px, nudge_py) = if max_x > min_x {
        let nx = if px < max_x { px + 1 } else { px - 1 };
        (nx, py)
    } else if max_y > min_y {
        let ny = if py < max_y { py + 1 } else { py - 1 };
        (px, ny)
    } else {
        return None;
    };
    let (n_abs_x, n_abs_y) = if is_virt {
        let (vx, vy, vw, vh) = virt;
        (
            pixel_to_abs(nudge_px.saturating_sub(vx), vw.max(1)),
            pixel_to_abs(nudge_py.saturating_sub(vy), vh.max(1)),
        )
    } else {
        let (pw, ph) = primary;
        (
            pixel_to_abs(nudge_px, pw.max(1)),
            pixel_to_abs(nudge_py, ph.max(1)),
        )
    };
    ((n_abs_x, n_abs_y) != (abs_x, abs_y)).then_some((n_abs_x, n_abs_y))
}

#[cfg(windows)]
fn win_compute_move_target(
    x: i32,
    y: i32,
    active_rect: Option<(i32, i32, u32, u32)>,
) -> (bool, i32, i32, i32, i32, u32) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
    };
    let primary = cached_screen_size();
    let virt = cached_virtual_desktop_bounds();
    let (is_virt, px, py, abs_x, abs_y) =
        win_move_target_from_bounds(x, y, active_rect, primary, virt);
    let mut flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE;
    if is_virt {
        flags |= MOUSEEVENTF_VIRTUALDESK;
    }
    (is_virt, px, py, abs_x, abs_y, flags)
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_button_flags(mask: u8, down: bool) -> Option<(u32, u32)> {
    const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
    const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
    const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
    const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
    const MOUSEEVENTF_XDOWN: u32 = 0x0080;
    const MOUSEEVENTF_XUP: u32 = 0x0100;
    match mask {
        m if m & tetherly_core::BTN_LEFT != 0 => Some((
            if down {
                MOUSEEVENTF_LEFTDOWN
            } else {
                MOUSEEVENTF_LEFTUP
            },
            0u32,
        )),
        m if m & tetherly_core::BTN_RIGHT != 0 => Some((
            if down {
                MOUSEEVENTF_RIGHTDOWN
            } else {
                MOUSEEVENTF_RIGHTUP
            },
            0u32,
        )),
        m if m & tetherly_core::BTN_MIDDLE != 0 => Some((
            if down {
                MOUSEEVENTF_MIDDLEDOWN
            } else {
                MOUSEEVENTF_MIDDLEUP
            },
            0u32,
        )),
        m if m & tetherly_core::BTN_X1 != 0 => Some((
            if down {
                MOUSEEVENTF_XDOWN
            } else {
                MOUSEEVENTF_XUP
            },
            1u32,
        )),
        m if m & tetherly_core::BTN_X2 != 0 => Some((
            if down {
                MOUSEEVENTF_XDOWN
            } else {
                MOUSEEVENTF_XUP
            },
            2u32,
        )),
        _ => None,
    }
}

#[cfg(windows)]
fn win_button_input(
    mask: u8,
    down: bool,
) -> Option<windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT> {
    win_button_flags(mask, down)
        .map(|(flags, mouse_data)| make_mouse_input(flags, 0, 0, mouse_data))
}

#[cfg(windows)]
fn win_inject_wheel(dx: i16, dy: i16) -> (usize, u32) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOUSEEVENTF_HWHEEL, MOUSEEVENTF_WHEEL};
    let mut inputs = Vec::with_capacity(2);
    if dy != 0 {
        let delta = i32::from(dy).saturating_mul(120);
        inputs.push(make_mouse_input(MOUSEEVENTF_WHEEL, 0, 0, delta as u32));
    }
    if dx != 0 {
        let delta = i32::from(dx).saturating_mul(120);
        inputs.push(make_mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, delta as u32));
    }
    let count = inputs.len();
    let sent = send_win_inputs(&mut inputs);
    (count, sent)
}

#[cfg(windows)]
fn win_key_input(
    code: u16,
    down: bool,
    mods: u8,
) -> windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP,
    };
    let _ = mods; // modifiers travel as their own key events
    let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
    match code {
        0x21..=0x28 // PageUp, PageDown, End, Home, Left, Up, Right, Down
        | 0x2D | 0x2E // Insert, Delete
        | 0x5B | 0x5C // LWIN, RWIN
        | 0x5D // VK_APPS (Context Menu)
        | 0xA3 | 0xA5 // RCONTROL, RMENU
        | 0x6F // VK_DIVIDE
        | 0x90 // VK_NUMLOCK
        | 0xA6..=0xB7 => {
            // Browser keys, Media keys, Launch keys
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        _ => {}
    }
    let scan = unsafe { MapVirtualKeyW(code as u32, 0) } as u16;
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: super::keymap_display::TETHERLY_WIN_INJECTED_MAGIC,
            },
        },
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn key_batch_has_modifier(keys: &[(u16, bool, u8)]) -> bool {
    keys.iter()
        .any(|&(code, _, _)| tetherly_core::modifier_for_vk(code).is_some())
}

#[cfg(windows)]
fn win_inject_keys(keys: &[(u16, bool, u8)]) -> u32 {
    let mut inputs: Vec<_> = keys
        .iter()
        .map(|&(code, down, mods)| win_key_input(code, down, mods))
        .collect();
    send_win_inputs(&mut inputs)
}

#[cfg(windows)]
fn win_inject_unicode(codepoint: u32) -> (usize, u32) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    };
    let Some(plan) = windows_unicode_plan(codepoint) else {
        return (0, 0);
    };
    match plan {
        WindowsUnicodePlan::VirtualKey(vk) => {
            let mut inputs = [win_key_input(vk, true, 0), win_key_input(vk, false, 0)];
            let sent = send_win_inputs(&mut inputs);
            (inputs.len(), sent)
        }
        WindowsUnicodePlan::Utf16Sequence(steps) => {
            let mut inputs: Vec<INPUT> = steps
                .into_iter()
                .map(|(unit, down)| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: 0,
                            wScan: unit,
                            dwFlags: if down {
                                KEYEVENTF_UNICODE
                            } else {
                                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                            },
                            time: 0,
                            dwExtraInfo: super::keymap_display::TETHERLY_WIN_INJECTED_MAGIC,
                        },
                    },
                })
                .collect();
            let count = inputs.len();
            let sent = send_win_inputs(&mut inputs);
            (count, sent)
        }
    }
}

#[cfg(windows)]
struct WinInjectDispatcher {
    shared: std::sync::Arc<(std::sync::Mutex<InjectQueue>, std::sync::Condvar)>,
}

#[cfg(windows)]
impl WinInjectDispatcher {
    fn enqueue(&self, op: InjectOp) {
        let coalesced = {
            let mut q = self
                .shared
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push(op)
        };
        if coalesced > 0 {
            INPUT_INJECT_COALESCED.fetch_add(coalesced, std::sync::atomic::Ordering::Relaxed);
        }
        self.shared.1.notify_one();
    }
}

#[cfg(windows)]
static WIN_DISPATCHER: std::sync::OnceLock<WinInjectDispatcher> = std::sync::OnceLock::new();

#[cfg(windows)]
fn win_inject_dispatcher() -> &'static WinInjectDispatcher {
    WIN_DISPATCHER.get_or_init(|| {
        const MOVE_DEDUP_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);
        let shared = std::sync::Arc::new((
            std::sync::Mutex::new(InjectQueue::with_capacity(WIN_INJECT_QUEUE_CAP)),
            std::sync::Condvar::new(),
        ));
        let worker_shared = std::sync::Arc::clone(&shared);
        if let Err(e) = std::thread::Builder::new()
            .name("tetherly-input-inject".into())
            .spawn(move || {
                if !super::promote_current_thread_realtime_input() {
                    tracing::debug!(
                        "input inject thread: priority lift declined; running at inherited priority"
                    );
                }
                let mut active_rect =
                    if HAS_TARGET_MONITOR_RECT.load(std::sync::atomic::Ordering::Acquire) {
                        *TARGET_MONITOR_RECT.lock().expect("target_monitor_rect")
                    } else {
                        None
                    };
                let mut last_move: Option<(bool, i32, i32, std::time::Instant)> = None;
                let mut last_slow_warn_ms: u64 = 0;
                let mut buttons_down: u8 = 0;
                let mut cursor_vanished_after_key = false;
                let mut move_policy = WinMoveInjectionPolicy::from_env();
                loop {
                    let (op, paired_btn, key_batch, pending_before, move_reset) = {
                        let mut q = worker_shared
                            .0
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        while q.len() == 0 {
                            q = worker_shared
                                .1
                                .wait(q)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                        let reset = q.take_move_reset();
                        let op = q.pop().expect("non-empty");
                        let paired_btn = if matches!(op, InjectOp::Move { .. }) {
                            q.pop_if_button()
                        } else {
                            None
                        };
                        let key_batch = if let InjectOp::Key { code, down, mods } = op {
                            let max_batch = if !down && move_policy.is_degraded() {
                                1
                            } else {
                                8
                            };
                            Some(q.pop_key_batch((code, down, mods), max_batch))
                        } else {
                            None
                        };
                        (op, paired_btn, key_batch, q.len(), reset)
                    };
                    if move_reset {
                        last_move = None;
                    }
                    let started = std::time::Instant::now();
                    let mut op_name = op.kind_name();
                    let mut ran_sendinput = true;
                    let mut full_batch_sent = false;
                    let mut standalone_sendinput_move = false;
                    let mut is_mouse_sendinput_other = false;
                    let mut forced_wake_only_while_degraded = false;
                    let mut batch_len: usize = 0;
                    let mut key_is_modifier = false;
                    match op {
                        InjectOp::Move { x, y } => {
                            let (is_virt, px, py, abs_x, abs_y, flags) =
                                win_compute_move_target(x, y, active_rect);
                            let is_dup = matches!(
                                last_move,
                                Some((lv, lx, ly, at))
                                    if lv == is_virt
                                        && lx == abs_x
                                        && ly == abs_y
                                        && at.elapsed() < MOVE_DEDUP_WINDOW
                            );
                            let paired = paired_btn.and_then(|(mask, down)| {
                                win_button_input(mask, down).map(|btn_input| (mask, down, btn_input))
                            });
                            if let Some((_, down, _)) = paired {
                                op_name = if down {
                                    "move_button_down"
                                } else {
                                    "move_button_up"
                                };
                            }
                            let wake_needed = cursor_vanished_after_key;
                            let plan = plan_win_move_dispatch(
                                &move_policy,
                                buttons_down,
                                paired.is_some(),
                                super::now_mono_ms(),
                                is_dup,
                                wake_needed,
                            );
                            forced_wake_only_while_degraded = plan.forced_wake_only_while_degraded;
                            if !plan.skip_move {
                                match plan.method {
                                    WinMoveMethod::SetCursorPos => {
                                        let moved_ok = unsafe {
                                            windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(
                                                px, py,
                                            ) != 0
                                        };
                                        if moved_ok {
                                            last_move = Some((
                                                is_virt,
                                                abs_x,
                                                abs_y,
                                                std::time::Instant::now(),
                                            ));
                                            super::keymap_display::bump_cursor_baseline_epoch();
                                        }
                                        if let Some((mask, down, btn_input)) = paired {
                                            let mut inputs = [btn_input];
                                            batch_len = 1;
                                            is_mouse_sendinput_other = true;
                                            let sent = send_win_inputs(&mut inputs);
                                            full_batch_sent = sent == 1;
                                            if full_batch_sent {
                                                if down {
                                                    buttons_down |= mask;
                                                } else {
                                                    buttons_down &= !mask;
                                                }
                                            }
                                        } else {
                                            ran_sendinput = false;
                                        }
                                    }
                                    WinMoveMethod::SendInput => {
                                        let mut move_inputs =
                                            Vec::with_capacity(if wake_needed { 3 } else { 2 });
                                        if wake_needed {
                                            let mut cur_pt =
                                                windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
                                            if unsafe {
                                                windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(
                                                    &mut cur_pt,
                                                )
                                            } != 0
                                                && (cur_pt.x, cur_pt.y) == (px, py)
                                            {
                                                if let Some((nudge_x, nudge_y)) = win_wake_nudge_abs(
                                                    px,
                                                    py,
                                                    abs_x,
                                                    abs_y,
                                                    is_virt,
                                                    active_rect,
                                                    cached_screen_size(),
                                                    cached_virtual_desktop_bounds(),
                                                ) {
                                                    move_inputs.push(make_mouse_input(
                                                        flags, nudge_x, nudge_y, 0,
                                                    ));
                                                }
                                            }
                                        }
                                        move_inputs.push(make_mouse_input(flags, abs_x, abs_y, 0));
                                        if is_virt {
                                            let move_count = move_inputs.len();
                                            let move_sent = send_win_inputs(&mut move_inputs);
                                            if move_sent > 0 {
                                                let mut actual =
                                                    windows_sys::Win32::Foundation::POINT {
                                                        x: 0,
                                                        y: 0,
                                                    };
                                                if unsafe {
                                                    windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(
                                                        &mut actual,
                                                    )
                                                } != 0
                                                    && (actual.x, actual.y) != (px, py)
                                                {
                                                    unsafe {
                                                        let _ = windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(px, py);
                                                    }
                                                }
                                            }
                                            let move_full = move_sent == move_count as u32;
                                            if move_full {
                                                last_move = Some((
                                                    is_virt,
                                                    abs_x,
                                                    abs_y,
                                                    std::time::Instant::now(),
                                                ));
                                                super::keymap_display::bump_cursor_baseline_epoch();
                                                cursor_vanished_after_key = false;
                                            }
                                            if let Some((mask, down, btn_input)) = paired {
                                                let mut btn_inputs = [btn_input];
                                                let btn_sent = send_win_inputs(&mut btn_inputs);
                                                batch_len = move_count + 1;
                                                is_mouse_sendinput_other = true;
                                                full_batch_sent = move_full && btn_sent == 1;
                                                if btn_sent == 1 {
                                                    if down {
                                                        buttons_down |= mask;
                                                    } else {
                                                        buttons_down &= !mask;
                                                    }
                                                }
                                            } else {
                                                batch_len = move_count;
                                                standalone_sendinput_move = true;
                                                full_batch_sent = move_full;
                                            }
                                        } else {
                                            let has_paired = paired.is_some();
                                            if let Some((_, _, btn_input)) = paired {
                                                move_inputs.push(btn_input);
                                            }
                                            batch_len = move_inputs.len();
                                            standalone_sendinput_move = !has_paired;
                                            is_mouse_sendinput_other = has_paired;
                                            let sent = send_win_inputs(&mut move_inputs);
                                            full_batch_sent = sent == batch_len as u32;
                                            if full_batch_sent {
                                                last_move = Some((
                                                    is_virt,
                                                    abs_x,
                                                    abs_y,
                                                    std::time::Instant::now(),
                                                ));
                                                super::keymap_display::bump_cursor_baseline_epoch();
                                                cursor_vanished_after_key = false;
                                                if let Some((mask, down, _)) = paired {
                                                    if down {
                                                        buttons_down |= mask;
                                                    } else {
                                                        buttons_down &= !mask;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if let Some((mask, down, btn_input)) = paired {
                                let mut inputs = [btn_input];
                                batch_len = 1;
                                is_mouse_sendinput_other = true;
                                let sent = send_win_inputs(&mut inputs);
                                full_batch_sent = sent == 1;
                                if full_batch_sent {
                                    if down {
                                        buttons_down |= mask;
                                    } else {
                                        buttons_down &= !mask;
                                    }
                                }
                            } else {
                                ran_sendinput = false;
                            }
                        }
                        InjectOp::Button { mask, down } => {
                            if let Some(btn_input) = win_button_input(mask, down) {
                                batch_len = 1;
                                is_mouse_sendinput_other = true;
                                let sent = send_win_inputs(&mut [btn_input]);
                                full_batch_sent = sent == 1;
                                if full_batch_sent {
                                    if down {
                                        buttons_down |= mask;
                                    } else {
                                        buttons_down &= !mask;
                                    }
                                }
                            } else {
                                ran_sendinput = false;
                            }
                        }
                        InjectOp::Wheel { dx, dy } => {
                            let (count, sent) = win_inject_wheel(dx, dy);
                            batch_len = count;
                            if batch_len == 0 {
                                ran_sendinput = false;
                            } else {
                                is_mouse_sendinput_other = true;
                                full_batch_sent = sent == batch_len as u32;
                            }
                        }
                        InjectOp::Key { .. } => {
                            if let Some(ref keys) = key_batch {
                                batch_len = keys.len();
                                key_is_modifier = key_batch_has_modifier(keys);
                                let sent = win_inject_keys(keys);
                                full_batch_sent = sent == batch_len as u32;
                                if sent > 0 && keys.iter().any(|&(_, down, _)| down) {
                                    cursor_vanished_after_key = true;
                                    last_move = None;
                                }
                            } else {
                                ran_sendinput = false;
                            }
                        }
                        InjectOp::Unicode { codepoint } => {
                            let (count, sent) = win_inject_unicode(codepoint);
                            batch_len = count;
                            if batch_len == 0 {
                                ran_sendinput = false;
                            } else {
                                full_batch_sent = sent == batch_len as u32;
                                if sent > 0 {
                                    cursor_vanished_after_key = true;
                                    last_move = None;
                                }
                            }
                        }
                        InjectOp::SetTargetMonitorRect(rect) => {
                            active_rect = rect;
                            last_move = None;
                            ran_sendinput = false;
                        }
                    }
                    if ran_sendinput {
                        let elapsed_us = started.elapsed().as_micros() as u64;
                        INPUT_INJECT_LAST_US.store(elapsed_us, std::sync::atomic::Ordering::Relaxed);
                        INPUT_INJECT_MAX_US
                            .fetch_max(elapsed_us, std::sync::atomic::Ordering::Relaxed);
                        let now = super::now_mono_ms();
                        let transition = match classify_win_sendinput_telemetry(
                            full_batch_sent,
                            standalone_sendinput_move,
                            is_mouse_sendinput_other,
                            forced_wake_only_while_degraded,
                            elapsed_us,
                        ) {
                            WinSendInputTelemetryKind::Move => {
                                move_policy.record_sendinput_move(elapsed_us, now)
                            }
                            WinSendInputTelemetryKind::Other => {
                                move_policy.record_sendinput_other(elapsed_us, now)
                            }
                            WinSendInputTelemetryKind::None => None,
                        };
                        if let Some(entered_degraded) = transition {
                            notify_input_degraded_changed(entered_degraded);
                            if entered_degraded {
                                tracing::warn!(
                                    elapsed_ms = elapsed_us / 1000,
                                    op = op_name,
                                    "Windows SendInput degraded; enabling SetCursorPos fast path for free-cursor moves"
                                );
                            } else {
                                tracing::info!(
                                    elapsed_ms = elapsed_us / 1000,
                                    "Windows SendInput recovered; returning to SendInput for all moves"
                                );
                            }
                        }
                        if elapsed_us >= 100_000 && super::due_after(now, last_slow_warn_ms, 2_000) {
                            last_slow_warn_ms = now;
                            let pending_after = worker_shared
                                .0
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .len();
                            tracing::warn!(
                                elapsed_ms = elapsed_us / 1000,
                                op = op_name,
                                batch_len,
                                buttons_down,
                                key_is_modifier,
                                pending = pending_after,
                                pending_before,
                                degraded = move_policy.is_degraded(),
                                "slow Windows input injection (SendInput)"
                            );
                        }
                    }
                }
            })
        {
            tracing::warn!(error = %e, "failed to spawn input inject thread");
        }
        WinInjectDispatcher { shared }
    })
}

/// Discard queued Windows `Move` and `Wheel` operations ahead of a fresh controller
/// `Enter` so stale backlog from a stalled `SendInput` never replays into the new session.
/// No-op when the dispatcher has not been initialized (or off Windows).
pub fn discard_pending_input_moves() {
    #[cfg(windows)]
    if let Some(dispatcher) = WIN_DISPATCHER.get() {
        let discarded_moves = {
            let mut q = dispatcher
                .shared
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.discard_queued_moves_and_wheels()
        };
        if discarded_moves > 0 {
            INPUT_INJECT_COALESCED.fetch_add(discarded_moves, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[cfg(windows)]
impl tetherly_core::InputSink for SystemInputSink {
    fn move_abs(&mut self, x: i32, y: i32) {
        win_inject_dispatcher().enqueue(InjectOp::Move { x, y });
    }

    fn button(&mut self, mask: u8, down: bool) {
        win_inject_dispatcher().enqueue(InjectOp::Button { mask, down });
    }

    fn wheel(&mut self, dx: i16, dy: i16) {
        win_inject_dispatcher().enqueue(InjectOp::Wheel { dx, dy });
    }

    fn key(&mut self, code: u16, down: bool, mods: u8) {
        win_inject_dispatcher().enqueue(InjectOp::Key { code, down, mods });
    }

    fn unicode(&mut self, codepoint: u32) {
        win_inject_dispatcher().enqueue(InjectOp::Unicode { codepoint });
    }

    fn set_target_monitor_rect(&mut self, rect: Option<(i32, i32, u32, u32)>) {
        let has_rect = rect.is_some();
        *TARGET_MONITOR_RECT.lock().expect("target_monitor_rect") = rect;
        HAS_TARGET_MONITOR_RECT.store(has_rect, std::sync::atomic::Ordering::Release);
        win_inject_dispatcher().enqueue(InjectOp::SetTargetMonitorRect(rect));
    }
}

#[cfg(target_os = "macos")]
pub(crate) const TETHERLY_INJECTED_MAGIC: i64 = 0x5445_5448_4552_4C59; // "TETHERLY" in ASCII

#[cfg(target_os = "macos")]
static MAC_LAST_INJECTED_POS: std::sync::Mutex<Option<(f64, f64)>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
static MAC_CLICK_CHAIN: std::sync::Mutex<MacClickChain> = std::sync::Mutex::new(MacClickChain {
    last_mask: 0,
    last_down_ms: None,
    last_pt: (0.0, 0.0),
    click_count: 0,
});

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct MacClickChain {
    last_mask: u8,
    last_down_ms: Option<u64>,
    last_pt: (f64, f64),
    click_count: i64,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl MacClickChain {
    pub(super) fn next_click_state(
        &mut self,
        mask: u8,
        down: bool,
        pt: (f64, f64),
        now_ms: u64,
    ) -> i64 {
        const CHAIN_WINDOW_MS: u64 = 500;
        const CHAIN_RADIUS_PT: f64 = 5.0;
        if down {
            let continues = self.last_mask == mask
                && self.last_down_ms.is_some_and(|prev| {
                    now_ms >= prev && now_ms.saturating_sub(prev) <= CHAIN_WINDOW_MS
                })
                && (pt.0 - self.last_pt.0).hypot(pt.1 - self.last_pt.1) <= CHAIN_RADIUS_PT;
            self.click_count = if continues {
                self.click_count.saturating_add(1).max(1)
            } else {
                1
            };
            self.last_mask = mask;
            self.last_down_ms = Some(now_ms);
            self.last_pt = pt;
            self.click_count
        } else if self.last_mask == mask && self.click_count > 0 {
            self.click_count
        } else {
            1
        }
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn mac_scroll_wheel_deltas(dx: i16, dy: i16) -> (i32, i32) {
    (dx.saturating_neg() as i32, dy as i32)
}

#[cfg(target_os = "macos")]
impl tetherly_core::InputSink for SystemInputSink {
    fn move_abs(&mut self, x: i32, y: i32) {
        use objc2_core_foundation::CGPoint;
        use objc2_core_graphics::{
            CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton,
        };

        let target_rect = if HAS_TARGET_MONITOR_RECT.load(std::sync::atomic::Ordering::Acquire) {
            *TARGET_MONITOR_RECT.lock().expect("target_monitor_rect")
        } else {
            None
        };
        let (px, py) = if let Some(mon) = target_rect {
            let (ix, iy) = monitor_norm_to_pixel(x, y, mon);
            (ix as f64, iy as f64)
        } else {
            let (vx, vy, vw, vh) = cached_virtual_desktop_bounds();
            // Round to nearest: must mirror the controller engine's rounded
            // norm/denorm, else each round trip truncates in one direction and
            // repeated crossings walk the cursor (production bug).
            let cx = vx as f64
                + (x.clamp(0, tetherly_core::SCREEN_UNITS) as f64 * (vw.saturating_sub(1) as f64)
                    / (tetherly_core::SCREEN_UNITS as f64))
                    .round();
            let cy = vy as f64
                + (y.clamp(0, tetherly_core::SCREEN_UNITS) as f64 * (vh.saturating_sub(1) as f64)
                    / (tetherly_core::SCREEN_UNITS as f64))
                    .round();
            (cx, cy)
        };
        let (dx, dy) = {
            let mut guard = MAC_LAST_INJECTED_POS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let delta = match *guard {
                Some((prev_x, prev_y)) => (px - prev_x, py - prev_y),
                None => (0.0, 0.0),
            };
            *guard = Some((px, py));
            delta
        };
        let pt = CGPoint { x: px, y: py };

        // v0.2.31: a move while an injected button is held is a DRAG to
        // AppKit — `MouseMoved` with a button down never selects text or
        // drags a window.
        let held = INJECTED_BUTTONS_DOWN.load(std::sync::atomic::Ordering::SeqCst);
        let (ev_type, btn) = match injected_move_kind(held) {
            InjectedMoveKind::Moved => (CGEventType::MouseMoved, CGMouseButton::Left),
            InjectedMoveKind::LeftDragged => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
            InjectedMoveKind::RightDragged => {
                (CGEventType::RightMouseDragged, CGMouseButton::Right)
            }
            InjectedMoveKind::OtherDragged => {
                (CGEventType::OtherMouseDragged, CGMouseButton::Center)
            }
        };
        if let Some(event) = CGEvent::new_mouse_event(None, ev_type, pt, btn) {
            if ev_type == CGEventType::OtherMouseDragged {
                if let Some(btn_num) = other_mouse_button_number(held) {
                    CGEvent::set_integer_value_field(Some(&event), CGEventField(3), btn_num);
                }
            }
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::MouseEventDeltaX,
                dx.round() as i64,
            );
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::MouseEventDeltaY,
                dy.round() as i64,
            );
            let held_keys = INJECTED_MODIFIER_KEYS.load(std::sync::atomic::Ordering::SeqCst);
            let mod_flags =
                CGEventFlags::from_bits_truncate(mac_modifier_flags_from_held_keys(held_keys));
            CGEvent::set_flags(Some(&event), mod_flags);
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::EventSourceUserData,
                TETHERLY_INJECTED_MAGIC,
            );
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        }
    }

    fn button(&mut self, mask: u8, down: bool) {
        use objc2_core_graphics::{
            CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton,
        };

        const K_CG_MOUSE_EVENT_BUTTON_NUMBER: u32 = 3;

        let (ev_type, btn, button_number) = match mask {
            m if m & tetherly_core::BTN_LEFT != 0 => (
                if down {
                    CGEventType::LeftMouseDown
                } else {
                    CGEventType::LeftMouseUp
                },
                CGMouseButton::Left,
                None,
            ),
            m if m & tetherly_core::BTN_RIGHT != 0 => (
                if down {
                    CGEventType::RightMouseDown
                } else {
                    CGEventType::RightMouseUp
                },
                CGMouseButton::Right,
                None,
            ),
            m if m & tetherly_core::BTN_MIDDLE != 0 => (
                if down {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                },
                CGMouseButton::Center,
                Some(2i64),
            ),
            m if m & tetherly_core::BTN_X1 != 0 => (
                if down {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                },
                CGMouseButton::Center,
                Some(3i64),
            ),
            m if m & tetherly_core::BTN_X2 != 0 => (
                if down {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                },
                CGMouseButton::Center,
                Some(4i64),
            ),
            _ => return,
        };
        if down {
            INJECTED_BUTTONS_DOWN.fetch_or(mask, std::sync::atomic::Ordering::SeqCst);
        } else {
            INJECTED_BUTTONS_DOWN.fetch_and(!mask, std::sync::atomic::Ordering::SeqCst);
        }

        let (px, py) = {
            let last = *MAC_LAST_INJECTED_POS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match last {
                Some(pos) => pos,
                None => {
                    if let Some(ev) = CGEvent::new(None) {
                        let loc = CGEvent::location(Some(&ev));
                        (loc.x, loc.y)
                    } else {
                        (0.0, 0.0)
                    }
                }
            }
        };
        let click_state = {
            let mut chain = MAC_CLICK_CHAIN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            chain.next_click_state(mask, down, (px, py), super::now_mono_ms())
        };
        let pt = objc2_core_foundation::CGPoint { x: px, y: py };
        if let Some(event) = CGEvent::new_mouse_event(None, ev_type, pt, btn) {
            if let Some(btn_num) = button_number {
                CGEvent::set_integer_value_field(
                    Some(&event),
                    CGEventField(K_CG_MOUSE_EVENT_BUTTON_NUMBER),
                    btn_num,
                );
            }
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::MouseEventClickState,
                click_state,
            );
            let held_keys = INJECTED_MODIFIER_KEYS.load(std::sync::atomic::Ordering::SeqCst);
            let mod_flags =
                CGEventFlags::from_bits_truncate(mac_modifier_flags_from_held_keys(held_keys));
            CGEvent::set_flags(Some(&event), mod_flags);
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::EventSourceUserData,
                TETHERLY_INJECTED_MAGIC,
            );
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        }
    }

    fn wheel(&mut self, dx: i16, dy: i16) {
        use objc2_core_graphics::{
            CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGScrollEventUnit,
        };

        let (wheel_x, wheel_y) = mac_scroll_wheel_deltas(dx, dy);
        let wheel_count = if dx != 0 { 2 } else { 1 };
        if let Some(event) = CGEvent::new_scroll_wheel_event2(
            None,
            CGScrollEventUnit::Line,
            wheel_count,
            wheel_y,
            wheel_x,
            0,
        ) {
            let held_keys = INJECTED_MODIFIER_KEYS.load(std::sync::atomic::Ordering::SeqCst);
            let mod_flags =
                CGEventFlags::from_bits_truncate(mac_modifier_flags_from_held_keys(held_keys));
            CGEvent::set_flags(Some(&event), mod_flags);
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::EventSourceUserData,
                TETHERLY_INJECTED_MAGIC,
            );
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        }
    }

    fn key(&mut self, code: u16, down: bool, _mods: u8) {
        use objc2_core_graphics::{CGEvent, CGEventField, CGEventTapLocation};

        if let Some(cg_code) = win_vk_to_mac_keycode(code) {
            // Modifier combos need the CGEventFlags: a synthetic Cmd keydown
            // followed by a synthetic grave tap is two unrelated keys to
            // macOS unless the tap carries kCGEventFlagMaskCommand (v0.2.27
            // — before this, every forwarded combo to a mac target, gestures
            // and plain typed shortcuts alike, arrived flag-less and macOS
            // saw none of them). Single transition rule: compute (flags to
            // post, tracker state to store after the post) in one place.
            let (flags_bits, new_keys) = injected_flags_from_held_keys(
                INJECTED_MODIFIER_KEYS.load(std::sync::atomic::Ordering::SeqCst),
                code,
                down,
            );
            let post_flags = objc2_core_graphics::CGEventFlags::from_bits_truncate(flags_bits);
            if let Some(event) = CGEvent::new_keyboard_event(None, cg_code, down) {
                CGEvent::set_integer_value_field(
                    Some(&event),
                    CGEventField::EventSourceUserData,
                    TETHERLY_INJECTED_MAGIC,
                );
                CGEvent::set_flags(Some(&event), post_flags);
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
            }
            INJECTED_MODIFIER_KEYS.store(new_keys, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn unicode(&mut self, codepoint: u32) {
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGEventCreateKeyboardEvent(
                source: *const std::ffi::c_void,
                virtual_key: u16,
                key_down: bool,
            ) -> *mut std::ffi::c_void;
            fn CGEventKeyboardSetUnicodeString(
                event: *mut std::ffi::c_void,
                string_length: usize,
                unicode_string: *const u16,
            );
            fn CGEventSetFlags(event: *mut std::ffi::c_void, flags: u64);
            fn CGEventSetIntegerValueField(event: *mut std::ffi::c_void, field: u32, value: i64);
            fn CGEventPost(tap: u32, event: *mut std::ffi::c_void);
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            fn CFRelease(cf: *const std::ffi::c_void);
        }
        const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;
        const K_CG_HID_EVENT_TAP: u32 = 0;

        let Some(ch) = char::from_u32(codepoint) else {
            return;
        };
        if ch == '\0' {
            return;
        }
        let mut utf16 = [0u16; 2];
        let (virtual_key, units): (u16, &[u16]) = match ch {
            '\r' | '\n' => (0x24, &[]), // kVK_Return
            '\t' => (0x30, &[]),        // kVK_Tab
            _ => (0, ch.encode_utf16(&mut utf16)),
        };
        unsafe {
            for down in [true, false] {
                let ev = CGEventCreateKeyboardEvent(std::ptr::null(), virtual_key, down);
                if !ev.is_null() {
                    if !units.is_empty() {
                        CGEventKeyboardSetUnicodeString(ev, units.len(), units.as_ptr());
                    }
                    CGEventSetFlags(ev, 0);
                    CGEventSetIntegerValueField(
                        ev,
                        K_CG_EVENT_SOURCE_USER_DATA,
                        TETHERLY_INJECTED_MAGIC,
                    );
                    CGEventPost(K_CG_HID_EVENT_TAP, ev);
                    CFRelease(ev.cast_const());
                }
            }
        }
    }

    fn set_target_monitor_rect(&mut self, rect: Option<(i32, i32, u32, u32)>) {
        let has_rect = rect.is_some();
        *TARGET_MONITOR_RECT.lock().expect("target_monitor_rect") = rect;
        HAS_TARGET_MONITOR_RECT.store(has_rect, std::sync::atomic::Ordering::Release);
        *MAC_LAST_INJECTED_POS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WindowsUnicodePlan {
    VirtualKey(u16),
    Utf16Sequence(Vec<(u16, bool)>),
}

/// Build the Windows `SendInput` dispatch plan for a Unicode codepoint:
/// `\r`/`\n` -> `VK_RETURN`, `\t` -> `VK_TAB`, and UTF-16 surrogate pairs
/// ordered `[HighDown, LowDown, HighUp, LowUp]` for atomic batch injection.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn windows_unicode_plan(codepoint: u32) -> Option<WindowsUnicodePlan> {
    let ch = char::from_u32(codepoint)?;
    if ch == '\0' {
        return None;
    }
    match ch {
        '\r' | '\n' => Some(WindowsUnicodePlan::VirtualKey(0x0D)),
        '\t' => Some(WindowsUnicodePlan::VirtualKey(0x09)),
        _ => {
            let mut utf16 = [0u16; 2];
            let units = ch.encode_utf16(&mut utf16);
            let mut steps = Vec::with_capacity(units.len() * 2);
            for &unit in units.iter() {
                steps.push((unit, true));
            }
            for &unit in units.iter() {
                steps.push((unit, false));
            }
            Some(WindowsUnicodePlan::Utf16Sequence(steps))
        }
    }
}

/// Map held `BTN_*` bits to macOS `kCGMouseEventButtonNumber` for
/// `CGEventType::OtherMouseDragged` (`2` middle, `3` X1, `4` X2).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn other_mouse_button_number(buttons_down: u8) -> Option<i64> {
    if buttons_down & tetherly_core::BTN_MIDDLE != 0 {
        Some(2)
    } else if buttons_down & tetherly_core::BTN_X1 != 0 {
        Some(3)
    } else if buttons_down & tetherly_core::BTN_X2 != 0 {
        Some(4)
    } else {
        None
    }
}

/// Mouse buttons currently held by the INJECTED pointer stream on this mac
/// target (`BTN_*` mask). A `MouseMoved` posted while a button is down is
/// not a drag to AppKit: selections, window drags and drag-and-drop need
/// `LeftMouseDragged` / `RightMouseDragged` / `OtherMouseDragged`, so
/// `move_abs` picks the event type from this state (v0.2.31). Process
/// global for the same reason as `INJECTED_MODIFIER_FLAGS`.
#[cfg(target_os = "macos")]
pub(super) static INJECTED_BUTTONS_DOWN: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// Which pointer-motion event an injected move must be, given the injected
/// buttons currently held. Precedence Left > Right > Middle mirrors
/// `SystemInputSink::button`'s mask decoding.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InjectedMoveKind {
    Moved,
    LeftDragged,
    RightDragged,
    OtherDragged,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn injected_move_kind(buttons_down: u8) -> InjectedMoveKind {
    if buttons_down & tetherly_core::BTN_LEFT != 0 {
        InjectedMoveKind::LeftDragged
    } else if buttons_down & tetherly_core::BTN_RIGHT != 0 {
        InjectedMoveKind::RightDragged
    } else if buttons_down
        & (tetherly_core::BTN_MIDDLE | tetherly_core::BTN_X1 | tetherly_core::BTN_X2)
        != 0
    {
        InjectedMoveKind::OtherDragged
    } else {
        InjectedMoveKind::Moved
    }
}

/// Next value of the injected-button tracker after a button event.
#[allow(dead_code)]
pub(super) fn next_injected_buttons(state: u8, mask: u8, down: bool) -> u8 {
    if down {
        state | mask
    } else {
        state & !mask
    }
}

/// Modifier state of the INJECTED keyboard stream on this mac target:
/// which Win32 modifier VKs are currently held by remote input. Process
/// global by nature — the real modifier state the system reacts to is
/// process-global too, and `SystemInputSink` is a stateless unit struct
/// shared by every node in the process.
#[cfg(target_os = "macos")]
pub(super) static INJECTED_MODIFIER_KEYS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn mac_modifier_flags_from_held_keys(active_for_post: u32) -> u64 {
    // Standard CGEventFlags masks (same numeric bits across all macOS SDKs).
    const MASK_SHIFT: u64 = 1 << 17;
    const MASK_CTRL: u64 = 1 << 18;
    const MASK_ALT: u64 = 1 << 19;
    const MASK_CMD: u64 = 1 << 20;

    let mut flags = 0u64;
    if active_for_post & ((1 << 0) | (1 << 1) | (1 << 2)) != 0 {
        flags |= MASK_SHIFT;
    }
    if active_for_post & ((1 << 3) | (1 << 4) | (1 << 5)) != 0 {
        flags |= MASK_CTRL;
    }
    if active_for_post & ((1 << 6) | (1 << 7) | (1 << 8)) != 0 {
        flags |= MASK_ALT;
    }
    if active_for_post & ((1 << 9) | (1 << 10)) != 0 {
        flags |= MASK_CMD;
    }
    flags
}

/// Pure per-key modifier tracker so releasing Left Shift while Right Shift is
/// still held preserves `MaskShift` (`1 << 17`), avoiding dual-side clobber.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn injected_flags_from_held_keys(held: u32, code: u16, down: bool) -> (u64, u32) {
    let key_bit = match code {
        0x10 => 1 << 0,
        0xA0 => 1 << 1,
        0xA1 => 1 << 2,
        0x11 => 1 << 3,
        0xA2 => 1 << 4,
        0xA3 => 1 << 5,
        0x12 => 1 << 6,
        0xA4 => 1 << 7,
        0xA5 => 1 << 8,
        0x5B => 1 << 9,
        0x5C => 1 << 10,
        _ => 0,
    };
    let next_held = if key_bit == 0 {
        held
    } else if down {
        held | key_bit
    } else {
        held & !key_bit
    };
    // KeyUp still carries the released modifier's mask (matching hardware events).
    let active_for_post = if key_bit != 0 && !down {
        held | key_bit
    } else {
        next_held
    };
    (
        mac_modifier_flags_from_held_keys(active_for_post),
        next_held,
    )
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub(super) static INJECTED_MODIFIER_FLAGS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// The keyboard-modifier `CGEventFlag` a Win32 VK carries, if any.
#[cfg(all(target_os = "macos", test))]
pub(super) fn modifier_event_flag(code: u16) -> Option<objc2_core_graphics::CGEventFlags> {
    use objc2_core_graphics::CGEventFlags;
    match code {
        0x10 | 0xA0 | 0xA1 => Some(CGEventFlags::MaskShift),
        0x11 | 0xA2 | 0xA3 => Some(CGEventFlags::MaskControl),
        0x12 | 0xA4 | 0xA5 => Some(CGEventFlags::MaskAlternate),
        0x5B | 0x5C => Some(CGEventFlags::MaskCommand),
        _ => None,
    }
}

/// One transition of the injected-modifier tracker. Returns the flags the
/// event must carry and the tracker state to store AFTER the event is
/// posted, in that order:
/// - modifier down: the mask joins the state before posting (the keydown
///   itself must already carry it);
/// - modifier up: the keyup still carries the mask (hardware behavior) and
///   the state drops it afterwards;
/// - any other key: post with the currently held masks, state unchanged.
#[cfg(all(target_os = "macos", test))]
pub(super) fn next_injected_flags(
    state: u64,
    code: u16,
    down: bool,
) -> (objc2_core_graphics::CGEventFlags, u64) {
    use objc2_core_graphics::CGEventFlags;
    let current = CGEventFlags::from_bits_truncate(state);
    match modifier_event_flag(code) {
        Some(f) if down => {
            let flags = current | f;
            (flags, flags.bits())
        }
        Some(f) => (current | f, state & !f.bits()),
        None => (current, state),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl tetherly_core::InputSink for SystemInputSink {
    fn move_abs(&mut self, _x: i32, _y: i32) {}
    fn button(&mut self, _mask: u8, _down: bool) {}
    fn wheel(&mut self, _dx: i16, _dy: i16) {}
    fn key(&mut self, _code: u16, _down: bool, _mods: u8) {}
    fn unicode(&mut self, _codepoint: u32) {}
    fn set_target_monitor_rect(&mut self, rect: Option<(i32, i32, u32, u32)>) {
        let has_rect = rect.is_some();
        *TARGET_MONITOR_RECT.lock().expect("target_monitor_rect") = rect;
        HAS_TARGET_MONITOR_RECT.store(has_rect, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_monitor_norm_to_virtual_desktop_covers_primary_right_and_negative_left() {
        // 1. Single primary monitor (0, 0, 1920, 1080)
        let virt_single = (0, 0, 1920, 1080);
        let mon_primary = (0, 0, 1920, 1080);
        assert_eq!(
            map_monitor_norm_to_virtual_desktop(0, 0, mon_primary, virt_single),
            (0, 0)
        );
        assert_eq!(
            map_monitor_norm_to_virtual_desktop(10_000, 10_000, mon_primary, virt_single),
            (65_535, 65_535)
        );
        let mid = map_monitor_norm_to_virtual_desktop(5_000, 5_000, mon_primary, virt_single);
        assert!((mid.0 - 32_768).abs() <= 20, "mid.0={}", mid.0);
        assert!((mid.1 - 32_768).abs() <= 35, "mid.1={}", mid.1);

        // 2. Right-secondary monitor (1920, 0, 1920, 1080) in (0, 0, 3840, 1080)
        let virt_right = (0, 0, 3840, 1080);
        let mon_right = (1920, 0, 1920, 1080);
        let r0 = map_monitor_norm_to_virtual_desktop(0, 0, mon_right, virt_right);
        assert!((r0.0 - 32_768).abs() <= 20 && r0.1 == 0, "r0={r0:?}");
        let r_mid = map_monitor_norm_to_virtual_desktop(5_000, 5_000, mon_right, virt_right);
        assert!((r_mid.0 - 49_152).abs() <= 20, "r_mid={r_mid:?}");
        assert_eq!(
            map_monitor_norm_to_virtual_desktop(10_000, 10_000, mon_right, virt_right),
            (65_535, 65_535)
        );

        // 3. Negative left-secondary monitor (-1920, 0, 1920, 1080) in (-1920, 0, 3840, 1080)
        let virt_left = (-1920, 0, 3840, 1080);
        let mon_left = (-1920, 0, 1920, 1080);
        assert_eq!(
            map_monitor_norm_to_virtual_desktop(0, 0, mon_left, virt_left),
            (0, 0)
        );
        let l_mid = map_monitor_norm_to_virtual_desktop(5_000, 5_000, mon_left, virt_left);
        assert!((l_mid.0 - 16_384).abs() <= 20, "l_mid={l_mid:?}");
        let l_end = map_monitor_norm_to_virtual_desktop(10_000, 10_000, mon_left, virt_left);
        assert!(
            (l_end.0 - 32_768).abs() <= 20 && l_end.1 == 65_535,
            "l_end={l_end:?}"
        );

        // macOS monitor pixel offset helper
        assert_eq!(monitor_norm_to_pixel(0, 0, mon_left), (-1920, 0));
        assert_eq!(monitor_norm_to_pixel(10_000, 10_000, mon_left), (-1, 1079));
        assert_eq!(monitor_norm_to_pixel(0, 0, mon_right), (1920, 0));
        assert_eq!(
            monitor_norm_to_pixel(10_000, 10_000, mon_right),
            (3839, 1079)
        );
    }

    #[test]
    fn injected_move_kind_covers_xbuttons() {
        assert_eq!(
            injected_move_kind(tetherly_core::BTN_X1),
            InjectedMoveKind::OtherDragged
        );
        assert_eq!(
            injected_move_kind(tetherly_core::BTN_X2),
            InjectedMoveKind::OtherDragged
        );
        assert_eq!(
            other_mouse_button_number(tetherly_core::BTN_MIDDLE),
            Some(2)
        );
        assert_eq!(other_mouse_button_number(tetherly_core::BTN_X1), Some(3));
        assert_eq!(other_mouse_button_number(tetherly_core::BTN_X2), Some(4));
        assert_eq!(other_mouse_button_number(0), None);
    }

    #[test]
    fn windows_unicode_plan_handles_control_keys_and_surrogate_pair_ordering() {
        assert_eq!(windows_unicode_plan(0), None);
        assert_eq!(
            windows_unicode_plan('\r' as u32),
            Some(WindowsUnicodePlan::VirtualKey(0x0D))
        );
        assert_eq!(
            windows_unicode_plan('\n' as u32),
            Some(WindowsUnicodePlan::VirtualKey(0x0D))
        );
        assert_eq!(
            windows_unicode_plan('\t' as u32),
            Some(WindowsUnicodePlan::VirtualKey(0x09))
        );
        assert_eq!(
            windows_unicode_plan('A' as u32),
            Some(WindowsUnicodePlan::Utf16Sequence(vec![
                (0x0041, true),
                (0x0041, false),
            ]))
        );
        // '😀' (U+1F600) -> UTF-16 surrogate pair [0xD83D, 0xDE00]
        // Must emit [HighDown, LowDown, HighUp, LowUp].
        assert_eq!(
            windows_unicode_plan('😀' as u32),
            Some(WindowsUnicodePlan::Utf16Sequence(vec![
                (0xD83D, true),
                (0xDE00, true),
                (0xD83D, false),
                (0xDE00, false),
            ]))
        );
    }

    #[test]
    fn pixel_to_abs_maps_bounds_and_midpoint() {
        assert_eq!(pixel_to_abs(0, 1920), 0);
        assert_eq!(pixel_to_abs(-10, 1920), 0);
        assert_eq!(pixel_to_abs(1919, 1920), 65_535);
        assert_eq!(pixel_to_abs(5000, 1920), 65_535);
        assert_eq!(pixel_to_abs(0, 1), 0);
        let mid = pixel_to_abs(960, 1920);
        assert!((mid - 32_785).abs() <= 2, "mid={mid}");
    }

    #[test]
    fn inject_queue_coalesces_consecutive_moves_without_reordering_buttons() {
        let mut q = InjectQueue::with_capacity(64);
        assert_eq!(q.push(InjectOp::Move { x: 1, y: 1 }), 0);
        assert_eq!(q.push(InjectOp::Move { x: 2, y: 2 }), 1);
        assert_eq!(
            q.push(InjectOp::Button {
                mask: tetherly_core::BTN_LEFT,
                down: true,
            }),
            0
        );
        assert_eq!(q.push(InjectOp::Move { x: 3, y: 3 }), 0);
        assert_eq!(q.push(InjectOp::Move { x: 4, y: 4 }), 1);
        assert_eq!(
            q.push(InjectOp::Button {
                mask: tetherly_core::BTN_LEFT,
                down: false,
            }),
            0
        );
        assert_eq!(q.coalesced_moves, 2);

        let drained: Vec<InjectOp> = std::iter::from_fn(|| q.pop()).collect();
        assert_eq!(
            drained,
            vec![
                InjectOp::Move { x: 2, y: 2 },
                InjectOp::Button {
                    mask: tetherly_core::BTN_LEFT,
                    down: true,
                },
                InjectOp::Move { x: 4, y: 4 },
                InjectOp::Button {
                    mask: tetherly_core::BTN_LEFT,
                    down: false,
                },
            ]
        );
    }

    #[test]
    fn inject_queue_evicts_moves_before_discrete_events_when_full() {
        let mut q = InjectQueue::with_capacity(3);
        assert_eq!(q.push(InjectOp::Move { x: 10, y: 10 }), 0);
        assert_eq!(
            q.push(InjectOp::Key {
                code: 0x41,
                down: true,
                mods: 0,
            }),
            0
        );
        assert_eq!(q.push(InjectOp::Move { x: 20, y: 20 }), 0);
        // Full at 3 entries: inserting KeyUp must evict a Move, keeping KeyDown/KeyUp intact.
        assert_eq!(
            q.push(InjectOp::Key {
                code: 0x41,
                down: false,
                mods: 0,
            }),
            1
        );
        let drained: Vec<InjectOp> = std::iter::from_fn(|| q.pop()).collect();
        assert_eq!(
            drained,
            vec![
                InjectOp::Key {
                    code: 0x41,
                    down: true,
                    mods: 0,
                },
                InjectOp::Move { x: 20, y: 20 },
                InjectOp::Key {
                    code: 0x41,
                    down: false,
                    mods: 0,
                },
            ]
        );
    }

    #[test]
    fn win_move_policy_enters_degraded_hysteresis_backoff_and_drag_fallback() {
        let mut p = WinMoveInjectionPolicy::default();
        assert!(!p.is_degraded());
        assert_eq!(p.choose(0, false, 1_000), WinMoveMethod::SendInput);

        // Single moderate stall (<80ms) does not degrade until 2 consecutive >=40ms stalls.
        assert_eq!(p.record_sendinput_move(45_000, 1_050), None);
        assert!(!p.is_degraded());
        // Healthy move resets slow streak.
        assert_eq!(p.record_sendinput_move(5_000, 1_070), None);
        assert_eq!(p.record_sendinput_move(45_000, 1_120), None);
        assert!(!p.is_degraded());
        // Two consecutive >=40ms stalls enter degraded mode at stage 0 (5s probe interval).
        assert_eq!(p.record_sendinput_move(42_000, 1_170), Some(true));
        assert!(p.is_degraded());
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[0]);

        // Free hover uses SetCursorPos inside the probe window, then probes via SendInput.
        assert_eq!(p.choose(0, false, 1_200), WinMoveMethod::SetCursorPos);
        assert_eq!(
            p.choose(0, false, 1_170 + WIN_SENDINPUT_PROBE_BACKOFF_MS[0] - 1),
            WinMoveMethod::SetCursorPos
        );
        assert_eq!(
            p.choose(0, false, 1_170 + WIN_SENDINPUT_PROBE_BACKOFF_MS[0]),
            WinMoveMethod::SendInput
        );

        // Default drag_uses_set_cursor_pos=false: active drags (and paired drag-end [Move, ButtonUp])
        // stay on SendInput so Chromium/Electron apps receive hardware drag move events cleanly.
        assert_eq!(
            p.choose(tetherly_core::BTN_LEFT, false, 1_200),
            WinMoveMethod::SendInput
        );
        assert_eq!(
            p.choose(
                tetherly_core::BTN_RIGHT,
                false,
                1_170 + WIN_SENDINPUT_PROBE_BACKOFF_MS[0]
            ),
            WinMoveMethod::SendInput
        );
        assert_eq!(
            p.choose(
                tetherly_core::BTN_LEFT,
                true,
                1_170 + WIN_SENDINPUT_PROBE_BACKOFF_MS[0]
            ),
            WinMoveMethod::SendInput
        );

        // Hover paired [Move, ButtonDown] NEVER probes when degraded and uses SetCursorPos.
        assert_eq!(
            p.choose(0, true, 1_170 + WIN_SENDINPUT_PROBE_BACKOFF_MS[0]),
            WinMoveMethod::SetCursorPos
        );

        // Failed probe (> RECOVER_US) stays degraded and advances backoff stage (5s -> 10s).
        let t_probe1 = 1_170 + WIN_SENDINPUT_PROBE_BACKOFF_MS[0];
        assert_eq!(p.record_sendinput_move(50_000, t_probe1), None);
        assert!(p.is_degraded());
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[1]);
        assert_eq!(
            p.choose(0, false, t_probe1 + WIN_SENDINPUT_PROBE_BACKOFF_MS[0]),
            WinMoveMethod::SetCursorPos
        );
        assert_eq!(
            p.choose(0, false, t_probe1 + WIN_SENDINPUT_PROBE_BACKOFF_MS[1]),
            WinMoveMethod::SendInput
        );

        // Hysteresis: 1 fast probe passes, immediately allows verification moves,
        // then 1 slow verification move resets recover_streak=0 and advances backoff (10s -> 20s).
        let t_probe2 = t_probe1 + WIN_SENDINPUT_PROBE_BACKOFF_MS[1];
        assert_eq!(p.record_sendinput_move(5_000, t_probe2), None);
        assert!(p.is_degraded());
        assert_eq!(p.choose(0, false, t_probe2 + 8), WinMoveMethod::SendInput);
        assert_eq!(p.record_sendinput_move(20_000, t_probe2 + 28), None);
        assert!(p.is_degraded());
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[2]);
        assert_eq!(
            p.choose(0, false, t_probe2 + 36),
            WinMoveMethod::SetCursorPos
        );

        // 3 consecutive fast moves exit degraded back to healthy.
        let t_probe3 = t_probe2 + 28 + WIN_SENDINPUT_PROBE_BACKOFF_MS[2];
        assert_eq!(p.choose(0, false, t_probe3), WinMoveMethod::SendInput);
        assert_eq!(p.record_sendinput_move(8_000, t_probe3 + 1), None);
        assert!(p.is_degraded());
        assert_eq!(p.choose(0, false, t_probe3 + 9), WinMoveMethod::SendInput);
        assert_eq!(p.record_sendinput_move(8_000, t_probe3 + 10), None);
        assert!(p.is_degraded());
        assert_eq!(p.choose(0, false, t_probe3 + 18), WinMoveMethod::SendInput);
        assert_eq!(p.record_sendinput_move(8_000, t_probe3 + 19), Some(false));
        assert!(!p.is_degraded());
        assert_eq!(p.choose(0, false, t_probe3 + 30), WinMoveMethod::SendInput);

        // Re-degrading within <60s of recovery advances backoff stage (20s -> 30s).
        assert_eq!(
            p.record_sendinput_move(WIN_SENDINPUT_DEGRADED_SINGLE_US, t_probe3 + 5_000),
            Some(true)
        );
        assert!(p.is_degraded());
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[3]);

        // Recover again, stay healthy >=60s -> probe_stage resets to 0.
        let t_probe4 = t_probe3 + 5_000 + WIN_SENDINPUT_PROBE_BACKOFF_MS[3];
        assert_eq!(p.record_sendinput_move(5_000, t_probe4), None);
        assert_eq!(p.record_sendinput_move(5_000, t_probe4 + 8), None);
        assert_eq!(p.record_sendinput_move(5_000, t_probe4 + 16), Some(false));
        assert!(!p.is_degraded());
        let t_healthy = t_probe4 + 16 + WIN_SENDINPUT_HEALTHY_RESET_MS;
        assert_eq!(p.record_sendinput_move(4_000, t_healthy), None);
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[0]);
        assert_eq!(
            p.record_sendinput_move(WIN_SENDINPUT_DEGRADED_SINGLE_US, t_healthy + 100),
            Some(true)
        );
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[0]);
    }

    #[test]
    fn win_move_policy_drag_override_and_record_sendinput_other() {
        assert!(!drag_uses_set_cursor_pos_from_val(None));
        assert!(!drag_uses_set_cursor_pos_from_val(Some("0")));
        assert!(!drag_uses_set_cursor_pos_from_val(Some("false")));
        assert!(drag_uses_set_cursor_pos_from_val(Some("1")));
        assert!(drag_uses_set_cursor_pos_from_val(Some("true")));
        assert!(drag_uses_set_cursor_pos_from_val(Some(" TRUE ")));

        let mut p = WinMoveInjectionPolicy::with_drag_uses_set_cursor_pos(true);
        // An 885ms button_down stall immediately enters degraded mode and updates last_sendinput_ms.
        assert_eq!(p.record_sendinput_other(885_000, 10_000), Some(true));
        assert!(p.is_degraded());
        // Free hover inside probe window uses SetCursorPos.
        assert_eq!(p.choose(0, false, 10_500), WinMoveMethod::SetCursorPos);
        // With opt-in TETHERLY_WIN_DRAG_SET_CURSOR_POS=1|true, both non-paired and paired drag
        // moves use SetCursorPos while degraded.
        assert_eq!(
            p.choose(tetherly_core::BTN_LEFT, false, 10_500),
            WinMoveMethod::SetCursorPos
        );
        assert_eq!(
            p.choose(tetherly_core::BTN_LEFT, true, 30_000),
            WinMoveMethod::SetCursorPos
        );

        // Fast non-move SendInput while degraded must not postpone the scheduled probe move.
        let t_probe = 10_000 + WIN_SENDINPUT_PROBE_BACKOFF_MS[0];
        assert_eq!(p.record_sendinput_other(1_000, t_probe - 1_000), None);
        assert!(p.is_degraded());
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[0]);
        assert_eq!(p.choose(0, false, t_probe), WinMoveMethod::SendInput);

        // Slow non-move SendInput while mid-recovery resets recover_streak=0 and backs off.
        assert_eq!(p.record_sendinput_move(5_000, t_probe), None);
        assert_eq!(p.choose(0, false, t_probe + 8), WinMoveMethod::SendInput);
        assert_eq!(p.record_sendinput_other(200_000, t_probe + 208), None);
        assert!(p.is_degraded());
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[1]);
        assert_eq!(
            p.choose(0, false, t_probe + 220),
            WinMoveMethod::SetCursorPos
        );

        // Fast button_down while degraded cannot exit degraded mode.
        assert_eq!(p.record_sendinput_other(1_000, t_probe + 300), None);
        assert!(p.is_degraded());

        // Slow (> WIN_SENDINPUT_RECOVER_US) non-move SendInput pushes back the scheduled
        // probe and advances probe stage.
        let t_next_probe = t_probe + 208 + WIN_SENDINPUT_PROBE_BACKOFF_MS[1];
        assert_eq!(p.record_sendinput_other(20_000, t_next_probe - 1_000), None);
        assert_eq!(p.probe_interval_ms(), WIN_SENDINPUT_PROBE_BACKOFF_MS[2]);
        assert_eq!(
            p.choose(0, false, t_next_probe),
            WinMoveMethod::SetCursorPos
        );
        let t_probe2 = t_next_probe - 1_000 + WIN_SENDINPUT_PROBE_BACKOFF_MS[2];
        assert_eq!(p.choose(0, false, t_probe2), WinMoveMethod::SendInput);

        // Backoff caps at last stage (60_000 ms).
        for i in 0..10u64 {
            assert_eq!(p.record_sendinput_other(200_000, 100_000 + i * 1_000), None);
        }
        assert_eq!(
            p.probe_interval_ms(),
            *WIN_SENDINPUT_PROBE_BACKOFF_MS.last().unwrap()
        );
    }

    #[test]
    fn key_batch_modifier_and_degraded_callback_behave_cleanly() {
        assert!(key_batch_has_modifier(&[
            (0x43, false, 0),
            (0xA2, false, 0)
        ]));
        assert!(key_batch_has_modifier(&[(0x10, true, 0)]));
        assert!(key_batch_has_modifier(&[(0x5B, true, 0)]));
        assert!(!key_batch_has_modifier(&[
            (0x43, false, 0),
            (0x41, true, 0)
        ]));

        static CB_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = CB_TEST_LOCK.lock().unwrap();
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let events_cb = std::sync::Arc::clone(&events);
        set_input_degraded_callback(std::sync::Arc::new(move |degraded| {
            events_cb.lock().unwrap().push(degraded);
        }));
        notify_input_degraded_changed(true);
        assert!(input_inject_degraded());
        notify_input_degraded_changed(false);
        assert!(!input_inject_degraded());
        assert_eq!(*events.lock().unwrap(), vec![true, false]);
    }

    #[test]
    fn inject_queue_coalesces_consecutive_wheels_and_preserves_order() {
        let mut q = InjectQueue::with_capacity(64);
        assert_eq!(q.push(InjectOp::Wheel { dx: 0, dy: 0 }), 0);
        assert_eq!(q.len(), 0);

        assert_eq!(q.push(InjectOp::Wheel { dx: 0, dy: 1 }), 0);
        assert_eq!(q.push(InjectOp::Wheel { dx: 1, dy: 2 }), 0);
        assert_eq!(q.len(), 1);
        assert_eq!(q.coalesced_wheels, 1);

        // Opposite consecutive deltas that cancel out drop the queued op completely.
        assert_eq!(q.push(InjectOp::Wheel { dx: -1, dy: -3 }), 0);
        assert_eq!(q.len(), 0);

        // Intervening Move prevents coalescing across cursor jumps.
        assert_eq!(q.push(InjectOp::Wheel { dx: 0, dy: -2 }), 0);
        assert_eq!(q.push(InjectOp::Move { x: 100, y: 200 }), 0);
        assert_eq!(q.push(InjectOp::Wheel { dx: 0, dy: -3 }), 0);
        let drained: Vec<InjectOp> = std::iter::from_fn(|| q.pop()).collect();
        assert_eq!(
            drained,
            vec![
                InjectOp::Wheel { dx: 0, dy: -2 },
                InjectOp::Move { x: 100, y: 200 },
                InjectOp::Wheel { dx: 0, dy: -3 },
            ]
        );
    }

    #[test]
    fn inject_queue_discard_moves_and_wheels_preserves_buttons_and_keys() {
        let mut q = InjectQueue::with_capacity(16);
        q.push(InjectOp::Move { x: 10, y: 10 });
        q.push(InjectOp::Button {
            mask: tetherly_core::BTN_LEFT,
            down: true,
        });
        q.push(InjectOp::Wheel { dx: 0, dy: 4 });
        q.push(InjectOp::Key {
            code: 0x43,
            down: true,
            mods: 0,
        });
        q.push(InjectOp::Move { x: 20, y: 20 });
        q.push(InjectOp::Button {
            mask: tetherly_core::BTN_LEFT,
            down: false,
        });

        let discarded_moves = q.discard_queued_moves_and_wheels();
        assert_eq!(discarded_moves, 2);
        assert!(q.take_move_reset());
        assert!(!q.take_move_reset());

        let drained: Vec<InjectOp> = std::iter::from_fn(|| q.pop()).collect();
        assert_eq!(
            drained,
            vec![
                InjectOp::Button {
                    mask: tetherly_core::BTN_LEFT,
                    down: true,
                },
                InjectOp::Key {
                    code: 0x43,
                    down: true,
                    mods: 0,
                },
                InjectOp::Button {
                    mask: tetherly_core::BTN_LEFT,
                    down: false,
                },
            ]
        );
    }

    #[test]
    fn inject_queue_pop_key_batch_groups_chords_and_splits_same_vk_taps() {
        let mut q = InjectQueue::with_capacity(16);
        // Ctrl+C down chord, then C+Ctrl up, then same-VK A down+up tap, then Move barrier.
        q.push(InjectOp::Key {
            code: 0x11,
            down: true,
            mods: 0,
        });
        q.push(InjectOp::Key {
            code: 0x43,
            down: true,
            mods: 0,
        });
        q.push(InjectOp::Key {
            code: 0x43,
            down: false,
            mods: 0,
        });
        q.push(InjectOp::Key {
            code: 0x11,
            down: false,
            mods: 0,
        });
        q.push(InjectOp::Key {
            code: 0x41,
            down: true,
            mods: 0,
        });
        q.push(InjectOp::Key {
            code: 0x41,
            down: false,
            mods: 0,
        });
        q.push(InjectOp::Move { x: 50, y: 60 });

        let Some(InjectOp::Key { code, down, mods }) = q.pop() else {
            panic!("expected key");
        };
        assert_eq!(
            q.pop_key_batch((code, down, mods), 8),
            vec![(0x11, true, 0), (0x43, true, 0)]
        );

        let Some(InjectOp::Key { code, down, mods }) = q.pop() else {
            panic!("expected key");
        };
        assert_eq!(
            q.pop_key_batch((code, down, mods), 8),
            vec![(0x43, false, 0), (0x11, false, 0), (0x41, true, 0)]
        );

        let Some(InjectOp::Key { code, down, mods }) = q.pop() else {
            panic!("expected key");
        };
        assert_eq!(
            q.pop_key_batch((code, down, mods), 8),
            vec![(0x41, false, 0)]
        );
        assert_eq!(q.pop(), Some(InjectOp::Move { x: 50, y: 60 }));
    }

    #[test]
    fn post_key_wake_plan_and_telemetry_respect_degraded_backoff() {
        let mut p = WinMoveInjectionPolicy::default();
        assert_eq!(
            p.record_sendinput_move(WIN_SENDINPUT_DEGRADED_SINGLE_US, 1_000),
            Some(true)
        );
        assert!(p.is_degraded());

        // Inside backoff window, normal hover uses SetCursorPos; post-key wake forces SendInput
        // and bypasses is_dup.
        let plan = plan_win_move_dispatch(&p, 0, false, 1_100, true, true);
        assert_eq!(plan.normal_method, WinMoveMethod::SetCursorPos);
        assert_eq!(plan.method, WinMoveMethod::SendInput);
        assert!(!plan.skip_move);
        assert!(plan.forced_wake_only_while_degraded);

        // Slow forced wake while degraded must NOT feed record_sendinput_move/other (keeps stage=0).
        assert_eq!(
            classify_win_sendinput_telemetry(
                true,
                true,
                false,
                plan.forced_wake_only_while_degraded,
                WIN_SENDINPUT_RECOVER_US + 5_000,
            ),
            WinSendInputTelemetryKind::None
        );

        // Fast forced wake still counts toward recovery.
        assert_eq!(
            classify_win_sendinput_telemetry(
                true,
                true,
                false,
                plan.forced_wake_only_while_degraded,
                WIN_SENDINPUT_RECOVER_US,
            ),
            WinSendInputTelemetryKind::Move
        );

        // Failed SendInput (incomplete batch / UIPI) never feeds move policy.
        assert_eq!(
            classify_win_sendinput_telemetry(false, true, false, false, 5),
            WinSendInputTelemetryKind::None
        );
        assert_eq!(
            classify_win_sendinput_telemetry(false, false, true, false, 5),
            WinSendInputTelemetryKind::None
        );

        // Forced wake also overrides paired_btn while degraded.
        let paired_wake = plan_win_move_dispatch(&p, 0, true, 1_100, false, true);
        assert_eq!(paired_wake.normal_method, WinMoveMethod::SetCursorPos);
        assert_eq!(paired_wake.method, WinMoveMethod::SendInput);
        assert!(!paired_wake.forced_wake_only_while_degraded);
    }

    #[test]
    fn inject_queue_preserves_release_ops_over_non_release_when_full() {
        let mut q = InjectQueue::with_capacity(3);
        q.push(InjectOp::Button {
            mask: tetherly_core::BTN_LEFT,
            down: false,
        });
        q.push(InjectOp::Key {
            code: 0x41,
            down: true,
            mods: 0,
        });
        q.push(InjectOp::Key {
            code: 0x42,
            down: false,
            mods: 0,
        });
        // Queue is full of discrete ops; pushing KeyDown must evict the older non-release KeyDown,
        // keeping both release ops intact.
        q.push(InjectOp::Key {
            code: 0x43,
            down: true,
            mods: 0,
        });
        let drained: Vec<InjectOp> = std::iter::from_fn(|| q.pop()).collect();
        assert_eq!(
            drained,
            vec![
                InjectOp::Button {
                    mask: tetherly_core::BTN_LEFT,
                    down: false,
                },
                InjectOp::Key {
                    code: 0x42,
                    down: false,
                    mods: 0,
                },
                InjectOp::Key {
                    code: 0x43,
                    down: true,
                    mods: 0,
                },
            ]
        );
    }

    #[test]
    fn paired_btn_mask_validation_rejects_unknown_bits_and_maps_valid_masks() {
        assert_eq!(win_button_flags(0, true), None);
        assert_eq!(win_button_flags(0x20, false), None);
        assert_eq!(
            win_button_flags(tetherly_core::BTN_LEFT, true),
            Some((0x0002, 0))
        );
        assert_eq!(
            win_button_flags(tetherly_core::BTN_LEFT, false),
            Some((0x0004, 0))
        );
        assert_eq!(
            win_button_flags(tetherly_core::BTN_X1, true),
            Some((0x0080, 1))
        );
        assert_eq!(
            win_button_flags(tetherly_core::BTN_X2, false),
            Some((0x0100, 2))
        );
    }

    #[test]
    fn win_multimon_roaming_and_wake_nudge_mapping() {
        let primary = (1920, 1080);
        let virt = (-1920, 0, 3840, 1080);
        let (is_virt, px, py, abs_x, abs_y) =
            win_move_target_from_bounds(0, 5_000, None, primary, virt);
        assert!(is_virt);
        assert_eq!((px, py), (-1920, 540));
        assert_eq!(abs_x, 0);
        assert!((abs_y - 32_768).abs() <= 35);

        let nudge = win_wake_nudge_abs(px, py, abs_x, abs_y, is_virt, None, primary, virt);
        assert!(nudge.is_some());
        assert_ne!(nudge.unwrap(), (abs_x, abs_y));

        // Single-monitor stays non-virtual-desk.
        let (is_virt_single, px_s, py_s, _, _) =
            win_move_target_from_bounds(5_000, 5_000, None, primary, (0, 0, 1920, 1080));
        assert!(!is_virt_single);
        assert_eq!((px_s, py_s), (960, 540));
    }

    #[test]
    fn mac_click_chain_and_hscroll_negation_helpers() {
        let mut chain = MacClickChain::default();
        assert_eq!(
            chain.next_click_state(tetherly_core::BTN_LEFT, true, (100.0, 200.0), 1_000),
            1
        );
        assert_eq!(
            chain.next_click_state(tetherly_core::BTN_LEFT, false, (100.0, 200.0), 1_040),
            1
        );
        assert_eq!(
            chain.next_click_state(tetherly_core::BTN_LEFT, true, (103.0, 202.0), 1_300),
            2
        );
        assert_eq!(
            chain.next_click_state(tetherly_core::BTN_LEFT, false, (103.0, 202.0), 1_340),
            2
        );
        // Outside 5.0 pt radius resets to 1.
        assert_eq!(
            chain.next_click_state(tetherly_core::BTN_LEFT, true, (120.0, 202.0), 1_450),
            1
        );
        // Outside 500ms window resets to 1.
        assert_eq!(
            chain.next_click_state(tetherly_core::BTN_LEFT, true, (120.0, 202.0), 2_000),
            1
        );
        // Different button resets to 1.
        assert_eq!(
            chain.next_click_state(tetherly_core::BTN_RIGHT, true, (120.0, 202.0), 2_100),
            1
        );

        assert_eq!(mac_scroll_wheel_deltas(3, -2), (-3, -2));
        assert_eq!(mac_scroll_wheel_deltas(-5, 4), (5, 4));
        assert_eq!(mac_scroll_wheel_deltas(i16::MIN, 0), (i16::MAX as i32, 0));
    }
}
