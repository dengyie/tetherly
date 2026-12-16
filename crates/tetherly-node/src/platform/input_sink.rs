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
pub(super) const WIN_SENDINPUT_PROBE_INTERVAL_MS: u64 = 3_000;

/// Method chosen for a Windows absolute pointer move.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WinMoveMethod {
    SendInput,
    SetCursorPos,
}

/// Adaptive move-injection policy for Windows `WinInjectDispatcher`.
///
/// While any mouse button is held (`buttons_down != 0`, e.g. drag-selecting text
/// or dragging windows), `SendInput` is ALWAYS used so applications and Chromium/
/// Electron renderers receive hardware-path drag motion. When free-cursor hover
/// `SendInput` stalls due to slow third-party `WH_MOUSE_LL` hooks, it switches
/// free hover (`buttons_down == 0`) to `SetCursorPos` while probing `SendInput`
/// periodically to auto-recover and keep `GetLastInputInfo` alive.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct WinMoveInjectionPolicy {
    degraded: bool,
    slow_streak: u8,
    last_sendinput_ms: u64,
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
impl WinMoveInjectionPolicy {
    pub(super) fn is_degraded(&self) -> bool {
        self.degraded
    }

    pub(super) fn choose(&self, buttons_down: u8, now_ms: u64) -> WinMoveMethod {
        if buttons_down != 0 || !self.degraded {
            return WinMoveMethod::SendInput;
        }
        if self.last_sendinput_ms == 0
            || now_ms < self.last_sendinput_ms
            || now_ms.saturating_sub(self.last_sendinput_ms) >= WIN_SENDINPUT_PROBE_INTERVAL_MS
        {
            WinMoveMethod::SendInput
        } else {
            WinMoveMethod::SetCursorPos
        }
    }

    /// Record completion of a `SendInput` move injection and return `Some(true)` on
    /// healthy -> degraded transition or `Some(false)` on degraded -> healthy recovery.
    pub(super) fn record_sendinput_move(&mut self, elapsed_us: u64, now_ms: u64) -> Option<bool> {
        self.last_sendinput_ms = now_ms;
        if !self.degraded {
            if elapsed_us >= WIN_SENDINPUT_DEGRADED_SINGLE_US {
                self.degraded = true;
                self.slow_streak = 0;
                return Some(true);
            }
            if elapsed_us >= WIN_SENDINPUT_DEGRADED_STREAK_US {
                self.slow_streak = self.slow_streak.saturating_add(1);
                if self.slow_streak >= WIN_SENDINPUT_DEGRADED_STREAK_COUNT {
                    self.degraded = true;
                    self.slow_streak = 0;
                    return Some(true);
                }
            } else {
                self.slow_streak = 0;
            }
            None
        } else if elapsed_us <= WIN_SENDINPUT_RECOVER_US {
            self.degraded = false;
            self.slow_streak = 0;
            Some(false)
        } else {
            None
        }
    }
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

#[cfg(windows)]
fn win_compute_move_target(
    x: i32,
    y: i32,
    active_rect: Option<(i32, i32, u32, u32)>,
) -> (bool, i32, i32, i32, i32, u32) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    if let Some(mon) = active_rect {
        let (px, py) = monitor_norm_to_pixel(x, y, mon);
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let (abs_x, abs_y) = map_monitor_norm_to_virtual_desktop(x, y, mon, (vx, vy, vw, vh));
        (
            true,
            px,
            py,
            abs_x,
            abs_y,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        )
    } else {
        let (w, h) = cached_screen_size();
        // Round to nearest: must mirror the controller engine's rounded
        // norm/denorm, else each round trip truncates in one direction and
        // repeated crossings walk the cursor (production bug).
        let px = ((x.clamp(0, tetherly_core::SCREEN_UNITS) as i64 * (w.saturating_sub(1) as i64)
            + tetherly_core::SCREEN_UNITS as i64 / 2)
            / (tetherly_core::SCREEN_UNITS as i64)) as i32;
        let py = ((y.clamp(0, tetherly_core::SCREEN_UNITS) as i64 * (h.saturating_sub(1) as i64)
            + tetherly_core::SCREEN_UNITS as i64 / 2)
            / (tetherly_core::SCREEN_UNITS as i64)) as i32;
        let abs_x = pixel_to_abs(px, w);
        let abs_y = pixel_to_abs(py, h);
        (
            false,
            px,
            py,
            abs_x,
            abs_y,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
        )
    }
}

#[cfg(windows)]
fn win_button_input(
    mask: u8,
    down: bool,
) -> Option<windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let (flags, mouse_data) = match mask {
        m if m & tetherly_core::BTN_LEFT != 0 => (
            if down {
                MOUSEEVENTF_LEFTDOWN
            } else {
                MOUSEEVENTF_LEFTUP
            },
            0u32,
        ),
        m if m & tetherly_core::BTN_RIGHT != 0 => (
            if down {
                MOUSEEVENTF_RIGHTDOWN
            } else {
                MOUSEEVENTF_RIGHTUP
            },
            0u32,
        ),
        m if m & tetherly_core::BTN_MIDDLE != 0 => (
            if down {
                MOUSEEVENTF_MIDDLEDOWN
            } else {
                MOUSEEVENTF_MIDDLEUP
            },
            0u32,
        ),
        m if m & tetherly_core::BTN_X1 != 0 => (
            if down {
                MOUSEEVENTF_XDOWN
            } else {
                MOUSEEVENTF_XUP
            },
            1u32,
        ),
        m if m & tetherly_core::BTN_X2 != 0 => (
            if down {
                MOUSEEVENTF_XDOWN
            } else {
                MOUSEEVENTF_XUP
            },
            2u32,
        ),
        _ => return None,
    };
    Some(make_mouse_input(flags, 0, 0, mouse_data))
}

#[cfg(windows)]
fn win_inject_wheel(dx: i16, dy: i16) {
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
    send_win_inputs(&mut inputs);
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
                dwExtraInfo: 0,
            },
        },
    }
}

#[cfg(windows)]
fn win_inject_key(code: u16, down: bool, mods: u8) {
    let mut inputs = [win_key_input(code, down, mods)];
    send_win_inputs(&mut inputs);
}

#[cfg(windows)]
fn win_inject_keys(keys: &[(u16, bool, u8)]) {
    let mut inputs: Vec<_> = keys
        .iter()
        .map(|&(code, down, mods)| win_key_input(code, down, mods))
        .collect();
    send_win_inputs(&mut inputs);
}

#[cfg(windows)]
fn win_inject_unicode(codepoint: u32) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    };
    let Some(plan) = windows_unicode_plan(codepoint) else {
        return;
    };
    match plan {
        WindowsUnicodePlan::VirtualKey(vk) => {
            win_inject_key(vk, true, 0);
            win_inject_key(vk, false, 0);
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
                            dwExtraInfo: 0,
                        },
                    },
                })
                .collect();
            if !inputs.is_empty() {
                unsafe {
                    SendInput(
                        inputs.len() as u32,
                        inputs.as_mut_ptr(),
                        std::mem::size_of::<INPUT>() as i32,
                    );
                }
            }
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
                let mut move_policy = WinMoveInjectionPolicy::default();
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
                            Some(q.pop_key_batch((code, down, mods), 8))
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
                    let mut standalone_sendinput_move = false;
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
                            let method = move_policy.choose(buttons_down, super::now_mono_ms());
                            let btn_opt = if let Some((mask, down)) = paired_btn {
                                if down {
                                    buttons_down |= mask;
                                } else {
                                    buttons_down &= !mask;
                                }
                                op_name = if down {
                                    "move_button_down"
                                } else {
                                    "move_button_up"
                                };
                                win_button_input(mask, down)
                            } else {
                                None
                            };
                            let mut inputs = Vec::with_capacity(2);
                            if !is_dup {
                                match method {
                                    WinMoveMethod::SetCursorPos => {
                                        unsafe {
                                            let _ = windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(px, py);
                                        }
                                        last_move = Some((
                                            is_virt,
                                            abs_x,
                                            abs_y,
                                            std::time::Instant::now(),
                                        ));
                                    }
                                    WinMoveMethod::SendInput => {
                                        if is_virt {
                                            unsafe {
                                                let _ = windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(px, py);
                                            }
                                        }
                                        inputs.push(make_mouse_input(flags, abs_x, abs_y, 0));
                                    }
                                }
                            }
                            if let Some(btn_input) = btn_opt {
                                inputs.push(btn_input);
                            }
                            if inputs.is_empty() {
                                ran_sendinput = false;
                            } else {
                                standalone_sendinput_move = !is_dup
                                    && method == WinMoveMethod::SendInput
                                    && btn_opt.is_none();
                                send_win_inputs(&mut inputs);
                                if !is_dup && method == WinMoveMethod::SendInput {
                                    last_move = Some((
                                        is_virt,
                                        abs_x,
                                        abs_y,
                                        std::time::Instant::now(),
                                    ));
                                }
                            }
                        }
                        InjectOp::Button { mask, down } => {
                            if let Some(btn_input) = win_button_input(mask, down) {
                                if down {
                                    buttons_down |= mask;
                                } else {
                                    buttons_down &= !mask;
                                }
                                send_win_inputs(&mut [btn_input]);
                            } else {
                                ran_sendinput = false;
                            }
                        }
                        InjectOp::Wheel { dx, dy } => win_inject_wheel(dx, dy),
                        InjectOp::Key { .. } => {
                            if let Some(ref keys) = key_batch {
                                win_inject_keys(keys);
                            } else {
                                ran_sendinput = false;
                            }
                        }
                        InjectOp::Unicode { codepoint } => win_inject_unicode(codepoint),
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
                        if standalone_sendinput_move {
                            let now = super::now_mono_ms();
                            if let Some(entered_degraded) =
                                move_policy.record_sendinput_move(elapsed_us, now)
                            {
                                if entered_degraded {
                                    tracing::warn!(
                                        elapsed_ms = elapsed_us / 1000,
                                        "Windows SendInput degraded; enabling SetCursorPos fast path for free-cursor moves"
                                    );
                                } else {
                                    tracing::info!(
                                        elapsed_ms = elapsed_us / 1000,
                                        "Windows SendInput recovered; returning to SendInput for all moves"
                                    );
                                }
                            }
                        }
                        if elapsed_us >= 100_000 {
                            let now = super::now_mono_ms();
                            if super::due_after(now, last_slow_warn_ms, 2_000) {
                                last_slow_warn_ms = now;
                                let pending_after = worker_shared
                                    .0
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .len();
                                tracing::warn!(
                                    elapsed_ms = elapsed_us / 1000,
                                    op = op_name,
                                    pending = pending_after,
                                    pending_before,
                                    degraded = move_policy.is_degraded(),
                                    "slow Windows input injection (SendInput)"
                                );
                            }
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
impl tetherly_core::InputSink for SystemInputSink {
    fn move_abs(&mut self, x: i32, y: i32) {
        use objc2_core_foundation::CGPoint;
        use objc2_core_graphics::{
            CGEvent, CGEventField, CGEventTapLocation, CGEventType, CGMouseButton,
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
            let (w, h) = cached_screen_size();
            // Round to nearest: must mirror the controller engine's rounded
            // norm/denorm, else each round trip truncates in one direction and
            // repeated crossings walk the cursor (production bug).
            let cx = (x.clamp(0, tetherly_core::SCREEN_UNITS) as f64
                * (w.saturating_sub(1) as f64)
                / (tetherly_core::SCREEN_UNITS as f64))
                .round();
            let cy = (y.clamp(0, tetherly_core::SCREEN_UNITS) as f64
                * (h.saturating_sub(1) as f64)
                / (tetherly_core::SCREEN_UNITS as f64))
                .round();
            (cx, cy)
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
                CGEventField::EventSourceUserData,
                TETHERLY_INJECTED_MAGIC,
            );
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        }
    }

    fn button(&mut self, mask: u8, down: bool) {
        use objc2_core_graphics::{
            CGEvent, CGEventField, CGEventTapLocation, CGEventType, CGMouseButton,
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
        let held = INJECTED_BUTTONS_DOWN.load(std::sync::atomic::Ordering::SeqCst);
        INJECTED_BUTTONS_DOWN.store(
            next_injected_buttons(held, mask, down),
            std::sync::atomic::Ordering::SeqCst,
        );

        let (cx, cy) = cursor_pos();
        let pt = objc2_core_foundation::CGPoint {
            x: cx as objc2_core_foundation::CGFloat,
            y: cy as objc2_core_foundation::CGFloat,
        };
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
                CGEventField::EventSourceUserData,
                TETHERLY_INJECTED_MAGIC,
            );
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        }
    }

    fn wheel(&mut self, dx: i16, dy: i16) {
        use objc2_core_graphics::{CGEvent, CGEventField, CGEventTapLocation, CGScrollEventUnit};

        let wheel_count = if dx != 0 { 2 } else { 1 };
        if let Some(event) = CGEvent::new_scroll_wheel_event2(
            None,
            CGScrollEventUnit::Line,
            wheel_count,
            dy as i32,
            dx as i32,
            0,
        ) {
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
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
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

/// Pure per-key modifier tracker so releasing Left Shift while Right Shift is
/// still held preserves `MaskShift` (`1 << 17`), avoiding dual-side clobber.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn injected_flags_from_held_keys(held: u32, code: u16, down: bool) -> (u64, u32) {
    // Standard CGEventFlags masks (same numeric bits across all macOS SDKs).
    const MASK_SHIFT: u64 = 1 << 17;
    const MASK_CTRL: u64 = 1 << 18;
    const MASK_ALT: u64 = 1 << 19;
    const MASK_CMD: u64 = 1 << 20;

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
    (flags, next_held)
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
    fn win_move_policy_enters_degraded_and_recovers_while_preserving_drag_sendinput() {
        let mut p = WinMoveInjectionPolicy::default();
        assert!(!p.is_degraded());
        assert_eq!(p.choose(0, 1_000), WinMoveMethod::SendInput);

        // Single moderate stall (<80ms) does not degrade until 2 consecutive >=40ms stalls.
        assert_eq!(p.record_sendinput_move(45_000, 1_050), None);
        assert!(!p.is_degraded());
        // Healthy move resets slow streak.
        assert_eq!(p.record_sendinput_move(5_000, 1_070), None);
        assert_eq!(p.record_sendinput_move(45_000, 1_120), None);
        assert!(!p.is_degraded());
        // Two consecutive >=40ms stalls enter degraded mode.
        assert_eq!(p.record_sendinput_move(42_000, 1_170), Some(true));
        assert!(p.is_degraded());

        // Free hover uses SetCursorPos inside the probe window, then probes via SendInput.
        assert_eq!(p.choose(0, 1_200), WinMoveMethod::SetCursorPos);
        assert_eq!(
            p.choose(0, 1_170 + WIN_SENDINPUT_PROBE_INTERVAL_MS - 1),
            WinMoveMethod::SetCursorPos
        );
        assert_eq!(
            p.choose(0, 1_170 + WIN_SENDINPUT_PROBE_INTERVAL_MS),
            WinMoveMethod::SendInput
        );

        // Critical invariant: active drag/selection (any button held) ALWAYS uses SendInput.
        assert_eq!(
            p.choose(tetherly_core::BTN_LEFT, 1_200),
            WinMoveMethod::SendInput
        );
        assert_eq!(
            p.choose(tetherly_core::BTN_RIGHT, 1_200),
            WinMoveMethod::SendInput
        );

        // Probe > RECOVER_US stays degraded; <= RECOVER_US exits degraded back to healthy.
        assert_eq!(p.record_sendinput_move(50_000, 4_200), None);
        assert!(p.is_degraded());
        assert_eq!(p.record_sendinput_move(10_000, 7_200), Some(false));
        assert!(!p.is_degraded());
        assert_eq!(p.choose(0, 7_210), WinMoveMethod::SendInput);

        // Single >=80ms stall immediately enters degraded mode.
        assert_eq!(
            p.record_sendinput_move(WIN_SENDINPUT_DEGRADED_SINGLE_US, 8_000),
            Some(true)
        );
        assert!(p.is_degraded());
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
}
