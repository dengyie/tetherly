// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

#[cfg(windows)]
pub(super) mod hook_wheel_state {
    thread_local! {
        static REMAINDER_X: std::cell::RefCell<i32> = const { std::cell::RefCell::new(0) };
        static REMAINDER_Y: std::cell::RefCell<i32> = const { std::cell::RefCell::new(0) };
    }

    /// One WM_MOUSEWHEEL/HWHEEL raw delta through the accumulator. Returns
    /// the (dx, dy) wheel lines deliverable with this event.
    pub(super) fn accumulate(raw_x: i32, raw_y: i32) -> (i16, i16) {
        let dy = REMAINDER_Y.with(|r| super::wheel_accumulate(&mut r.borrow_mut(), raw_y));
        let dx = REMAINDER_X.with(|r| super::wheel_accumulate(&mut r.borrow_mut(), raw_x));
        (dx, dy)
    }

    /// Clear accumulated sub-detent wheel remainders across seat transitions.
    pub(super) fn clear() {
        REMAINDER_X.with(|r| *r.borrow_mut() = 0);
        REMAINDER_Y.with(|r| *r.borrow_mut() = 0);
    }
}

/// Arm/disarm the keyboard hook on the capture thread. The keyboard hook
/// records real keystrokes, so it is only armed while the seat is on the
/// remote machine; mouse capture stays on for edge-crossing detection and
/// reads cursor position only.
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
pub struct HookControl {
    thread_id: u32,
}

#[cfg(windows)]
// Deskflow kHOOK_RELAY_EVENTS: true while this node controls a remote
// seat — the mouse hook swallows physical motion/button events (local
// cursor frozen, local UI blind to the hand) and only relays deltas.
// Toggled from the runtime via WM_HOOK_KB_ON/OFF on the hook pump
// thread; read lock-free in the LL callback and by `HookControl`.
pub(super) static MOUSE_RELAY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
pub(super) fn refresh_win_hook_screen_size() {
    let _ = refresh_screen_size();
}

/// Edges (outer 4 px) and cold baseline still consult `GetCursorPos` so held
/// edge pushes measure movement past the clamped cursor; interior moves
/// already know `mi.pt - prev_pt` with zero win32k syscall.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn win_local_move_needs_cursor_pos(
    x: i32,
    y: i32,
    sw: i32,
    sh: i32,
    has_baseline: bool,
) -> bool {
    const EDGE_MARGIN_PX: i32 = 4;
    if !has_baseline || sw <= EDGE_MARGIN_PX * 2 || sh <= EDGE_MARGIN_PX * 2 {
        return true;
    }
    x <= EDGE_MARGIN_PX
        || x >= sw - 1 - EDGE_MARGIN_PX
        || y <= EDGE_MARGIN_PX
        || y >= sh - 1 - EDGE_MARGIN_PX
}

#[cfg(windows)]
impl HookControl {
    pub fn is_armed(&self) -> bool {
        MOUSE_RELAY.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn reload_hotkeys(&self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        const WM_HOOK_HOTKEYS_RELOAD: u32 = 0x8000 + 3; // WM_APP + 3
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_HOOK_HOTKEYS_RELOAD, 0, 0);
        }
    }

    /// v0.2.33: hide the system cursors ahead of the center park warp so
    /// the arrow never paints at screen center (production 13:05:10.998
    /// warp vs 13:05:11.004 hidden — a visible flash on every entry). The
    /// later `set_keyboard(true)` hide is then an idempotent no-op.
    pub fn hide_cursor(&self) {
        system_cursor::hide();
    }

    pub fn set_keyboard(&self, on: bool) -> Result<(), CoreError> {
        use windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        const WM_HOOK_KB_ON: u32 = 0x8000 + 1; // WM_APP + 1
        const WM_HOOK_KB_OFF: u32 = 0x8000 + 2; // WM_APP + 2
                                                // v0.2.32: the seat leaving this machine hides the parked Windows
                                                // cursor; the seat returning restores the scheme (mirror of the
                                                // macOS `set_mouse_cursor_associated(!on)` in the other impl).
                                                // Done here on the runtime thread, not on the hook pump: the
                                                // SetSystemCursor loop is ~14 USER calls and must never sit in
                                                // the LL hook callback's latency budget.
        if on {
            system_cursor::hide();
        } else {
            system_cursor::restore(false);
        }
        unsafe {
            if PostThreadMessageW(
                self.thread_id,
                if on { WM_HOOK_KB_ON } else { WM_HOOK_KB_OFF },
                0,
                0,
            ) == 0
            {
                return Err(CoreError::Json("PostThreadMessageW failed".into()));
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
pub struct HookControl {
    pub(super) keyboard_armed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) tap_port: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(super) dock_tap_port: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(super) pressed_modifiers: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<u16>>>,
    pub(super) tx: InputHookSender,
}

#[cfg(target_os = "macos")]
static MAC_TAP_PORT_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub(super) fn clear_mac_tap_slot(slot: &std::sync::atomic::AtomicUsize) {
    let _gate = MAC_TAP_PORT_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slot.store(0, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(target_os = "macos")]
impl HookControl {
    pub fn is_armed(&self) -> bool {
        self.keyboard_armed
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// macOS hides through `set_keyboard` (dissociate + CGDisplayHideCursor
    /// path); the pre-warp hide step is Windows-only.
    pub fn hide_cursor(&self) {}

    pub fn reload_hotkeys(&self) {}

    pub fn set_keyboard(&self, on: bool) -> Result<(), CoreError> {
        let prev = self
            .keyboard_armed
            .swap(on, std::sync::atomic::Ordering::SeqCst);
        if on {
            let _ = screen_size();
            let _gate = MAC_TAP_PORT_GATE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Proactively ensure the event taps are enabled in WindowServer whenever arming
            let port_addr = self.tap_port.load(std::sync::atomic::Ordering::SeqCst);
            if port_addr != 0 {
                let port = unsafe { &*(port_addr as *const objc2_core_foundation::CFMachPort) };
                objc2_core_graphics::CGEvent::tap_enable(port, true);
            }
            let dock_addr = self.dock_tap_port.load(std::sync::atomic::Ordering::SeqCst);
            if dock_addr != 0 {
                let dock_port =
                    unsafe { &*(dock_addr as *const objc2_core_foundation::CFMachPort) };
                objc2_core_graphics::CGEvent::tap_enable(dock_port, true);
            }
        } else {
            {
                let _gate = MAC_TAP_PORT_GATE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let dock_addr = self.dock_tap_port.load(std::sync::atomic::Ordering::SeqCst);
                if dock_addr != 0 {
                    let dock_port =
                        unsafe { &*(dock_addr as *const objc2_core_foundation::CFMachPort) };
                    objc2_core_graphics::CGEvent::tap_enable(dock_port, false);
                }
            }
            if let Ok(mut pressed) = self.pressed_modifiers.lock() {
                // Seat returning to Local: flush key-up events for any held modifiers to remote
                // before clearing, preventing stuck modifiers (Shift, Ctrl, Alt, Command) on target.
                for mac_key in pressed.drain() {
                    if let Some(vk) = mac_keycode_to_win_vk(mac_key) {
                        let _ = self.tx.send(RawInput::Key {
                            code: vk,
                            down: false,
                        });
                    }
                }
            }
            super::hooks_mac::drain_swallowed_mac_keys(&self.tx);
        }
        if prev != on {
            // Deskflow OSXScreen::leave / OSXScreen::enter alignment:
            // When leaving local screen (on = true), disassociate hardware mouse cursor
            // so raw deltas stream smoothly to target without macOS screen border friction.
            // When returning home (on = false), re-associate hardware mouse cursor.
            set_mouse_cursor_associated(!on);
        }
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
#[derive(Debug, Clone, Copy)]
pub struct HookControl;

#[cfg(not(any(windows, target_os = "macos")))]
impl HookControl {
    pub fn is_armed(&self) -> bool {
        false
    }

    pub fn hide_cursor(&self) {}

    pub fn reload_hotkeys(&self) {}

    pub fn set_keyboard(&self, _on: bool) -> Result<(), CoreError> {
        Ok(())
    }
}

#[cfg(windows)]
pub fn is_crossing_modifier_held(modifier: crate::store::CrossingModifier) -> bool {
    use crate::store::CrossingModifier;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let vk = match modifier {
        CrossingModifier::None => return true,
        CrossingModifier::Ctrl => 0x11,  // VK_CONTROL
        CrossingModifier::Alt => 0x12,   // VK_MENU
        CrossingModifier::Shift => 0x10, // VK_SHIFT
    };
    unsafe { GetAsyncKeyState(vk) < 0 }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn is_crossing_modifier_held(modifier: crate::store::CrossingModifier) -> bool {
    matches!(modifier, crate::store::CrossingModifier::None)
}

/// Install the low-level mouse hook (always) on a dedicated pumped thread and
/// stream raw events into `tx`. Injected events (this node's own SendInput on
/// a single-machine setup) are filtered out, so a machine that is both
/// controller and controlled cannot feed itself back. The keyboard hook is
/// armed later through the returned control handle, once the seat moves
/// remote.
#[cfg(windows)]
pub fn start_input_hooks(tx: InputHookSender) -> Result<HookControl, CoreError> {
    use windows_sys::Win32::Foundation::{GetLastError, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
        MOD_SHIFT, MOD_WIN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HHOOK, HOOKPROC, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN,
        LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL,
        WM_HOTKEY, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
        WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
        WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    const WM_HOOK_KB_ON: u32 = 0x8000 + 1; // WM_APP + 1
    const WM_HOOK_KB_OFF: u32 = 0x8000 + 2; // WM_APP + 2
    const WM_HOOK_HOTKEYS_RELOAD: u32 = 0x8000 + 3; // WM_APP + 3

    use std::sync::atomic::Ordering;

    // Process-level single-start guard that releases on startup failure or pump
    // exit, so retries (or unit harnesses) never strand hooks permanently locked.
    static HOOKS_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if HOOKS_ACTIVE
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(CoreError::Json("input hooks already started".into()));
    }

    // Previous physical mouse position + warp gate live in hook_move_state
    // (module level) so the warp-echo/baseline coupling is unit-testable;
    // LL hooks deliver every event on `"tetherly-input-hooks"`, so thread-local
    // channel state is both lock-free and cleaned up on exit.
    std::thread_local! {
        static HOOK_TX: std::cell::RefCell<Option<InputHookSender>> =
            const { std::cell::RefCell::new(None) };
    }

    // Tracks which VK codes had their KEYDOWN swallowed while MOUSE_RELAY was
    // armed so only matching KEYUPs are swallowed (a key pressed locally
    // before crossing still gets its local KEYUP) and any held keys are
    // flushed as remote KEYUPs when returning home.
    static SWALLOWED_KEYS: [std::sync::atomic::AtomicBool; 256] =
        [const { std::sync::atomic::AtomicBool::new(false) }; 256];
    refresh_win_hook_screen_size();

    // WM_MOUSEMOVE plus the button/wheel events the roaming engine relays:
    // everything the physical mouse generates that must not reach local
    // apps while controlling.
    fn is_mouse_motion_event(ev: u32) -> bool {
        matches!(
            ev,
            WM_MOUSEMOVE
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_RBUTTONDOWN
                | WM_RBUTTONUP
                | WM_MBUTTONDOWN
                | WM_MBUTTONUP
                | WM_XBUTTONDOWN
                | WM_XBUTTONUP
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
        )
    }

    unsafe fn push(ev: RawInput) {
        HOOK_TX.with(|cell| {
            if let Some(tx) = cell.borrow().as_ref() {
                // Best effort under a stalled consumer: the system unhooks a slow
                // low-level hook anyway, so never block the callback.
                let _ = tx.send(ev);
            }
        });
    }

    unsafe fn flush_swallowed_keys() {
        for (vk, slot) in SWALLOWED_KEYS.iter().enumerate() {
            if slot.swap(false, Ordering::SeqCst) {
                push(RawInput::Key {
                    code: vk as u16,
                    down: false,
                });
            }
        }
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            if code >= 0 && lparam != 0 {
                let mi = &*(lparam as *const MSLLHOOKSTRUCT);
                let ev = wparam as u32;
                let is_injected = (mi.flags & LLMHF_INJECTED) != 0;
                if is_injected && ev == WM_MOUSEMOVE {
                    super::keymap_display::bump_cursor_baseline_epoch();
                }
                // Never re-capture this node's own injected input (filter strictly by magic tag).
                if !is_injected
                    || mi.dwExtraInfo != super::keymap_display::TETHERLY_WIN_INJECTED_MAGIC
                {
                    if MOUSE_RELAY.load(Ordering::Acquire) && is_mouse_motion_event(ev) {
                        if ev == WM_MOUSEMOVE {
                            let mut cur = POINT { x: 0, y: 0 };
                            if GetCursorPos(&mut cur) != 0 {
                                let dx = mi.pt.x - cur.x;
                                let dy = mi.pt.y - cur.y;
                                let (sw, sh) = cached_screen_size();
                                let bogus = hook_delta_is_bogus(dx, dy, sw, sh);
                                if (dx != 0 || dy != 0) && !bogus {
                                    push(RawInput::Move {
                                        x: mi.pt.x,
                                        y: mi.pt.y,
                                        dx,
                                        dy,
                                    });
                                }
                            }
                        } else {
                            match ev {
                                WM_LBUTTONDOWN => push(RawInput::Button {
                                    mask: tetherly_core::BTN_LEFT,
                                    down: true,
                                }),
                                WM_LBUTTONUP => push(RawInput::Button {
                                    mask: tetherly_core::BTN_LEFT,
                                    down: false,
                                }),
                                WM_RBUTTONDOWN => push(RawInput::Button {
                                    mask: tetherly_core::BTN_RIGHT,
                                    down: true,
                                }),
                                WM_RBUTTONUP => push(RawInput::Button {
                                    mask: tetherly_core::BTN_RIGHT,
                                    down: false,
                                }),
                                WM_MBUTTONDOWN => push(RawInput::Button {
                                    mask: tetherly_core::BTN_MIDDLE,
                                    down: true,
                                }),
                                WM_MBUTTONUP => push(RawInput::Button {
                                    mask: tetherly_core::BTN_MIDDLE,
                                    down: false,
                                }),
                                WM_XBUTTONDOWN => {
                                    if let Some(mask) = xbutton_mask(mi.mouseData) {
                                        push(RawInput::Button { mask, down: true });
                                    }
                                }
                                WM_XBUTTONUP => {
                                    if let Some(mask) = xbutton_mask(mi.mouseData) {
                                        push(RawInput::Button { mask, down: false });
                                    }
                                }
                                WM_MOUSEWHEEL => {
                                    let raw = mouse_data_high_word_signed(mi.mouseData);
                                    let (dx_lines, dy_lines) = hook_wheel_state::accumulate(0, raw);
                                    if dx_lines != 0 || dy_lines != 0 {
                                        push(RawInput::Wheel {
                                            dx: dx_lines,
                                            dy: dy_lines,
                                        });
                                    }
                                }
                                WM_MOUSEHWHEEL => {
                                    let raw = mouse_data_high_word_signed(mi.mouseData);
                                    let (dx_lines, dy_lines) = hook_wheel_state::accumulate(raw, 0);
                                    if dx_lines != 0 || dy_lines != 0 {
                                        push(RawInput::Wheel {
                                            dx: dx_lines,
                                            dy: dy_lines,
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                        return 1;
                    }
                    match ev {
                        WM_MOUSEMOVE => {
                            if hook_move_state::take_warp_echo_reset_baseline(mi.pt.x, mi.pt.y) {
                                return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
                            }
                            let (vx, vy, vw, vh) =
                                super::keymap_display::cached_virtual_desktop_bounds();
                            let cur = if win_local_move_needs_cursor_pos(
                                mi.pt.x - vx,
                                mi.pt.y - vy,
                                vw,
                                vh,
                                hook_move_state::has_baseline(),
                            ) {
                                let mut pt = POINT { x: 0, y: 0 };
                                (GetCursorPos(&mut pt) != 0).then_some((pt.x, pt.y))
                            } else {
                                None
                            };
                            let (mut dx, mut dy) = hook_move_state::advance(mi.pt.x, mi.pt.y, cur);
                            if hook_delta_is_bogus(dx, dy, vw, vh) {
                                dx = 0;
                                dy = 0;
                            }
                            push(RawInput::Move {
                                x: mi.pt.x,
                                y: mi.pt.y,
                                dx,
                                dy,
                            })
                        }
                        WM_LBUTTONDOWN => push(RawInput::Button {
                            mask: tetherly_core::BTN_LEFT,
                            down: true,
                        }),
                        WM_LBUTTONUP => push(RawInput::Button {
                            mask: tetherly_core::BTN_LEFT,
                            down: false,
                        }),
                        WM_RBUTTONDOWN => push(RawInput::Button {
                            mask: tetherly_core::BTN_RIGHT,
                            down: true,
                        }),
                        WM_RBUTTONUP => push(RawInput::Button {
                            mask: tetherly_core::BTN_RIGHT,
                            down: false,
                        }),
                        WM_MBUTTONDOWN => push(RawInput::Button {
                            mask: tetherly_core::BTN_MIDDLE,
                            down: true,
                        }),
                        WM_MBUTTONUP => push(RawInput::Button {
                            mask: tetherly_core::BTN_MIDDLE,
                            down: false,
                        }),
                        WM_XBUTTONDOWN => {
                            if let Some(mask) = xbutton_mask(mi.mouseData) {
                                push(RawInput::Button { mask, down: true });
                            }
                        }
                        WM_XBUTTONUP => {
                            if let Some(mask) = xbutton_mask(mi.mouseData) {
                                push(RawInput::Button { mask, down: false });
                            }
                        }
                        WM_MOUSEWHEEL => {
                            let raw = mouse_data_high_word_signed(mi.mouseData);
                            let (dx_lines, dy_lines) = hook_wheel_state::accumulate(0, raw);
                            if dx_lines != 0 || dy_lines != 0 {
                                push(RawInput::Wheel {
                                    dx: dx_lines,
                                    dy: dy_lines,
                                });
                            }
                        }
                        WM_MOUSEHWHEEL => {
                            let raw = mouse_data_high_word_signed(mi.mouseData);
                            let (dx_lines, dy_lines) = hook_wheel_state::accumulate(raw, 0);
                            if dx_lines != 0 || dy_lines != 0 {
                                push(RawInput::Wheel {
                                    dx: dx_lines,
                                    dy: dy_lines,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
        }))
        .unwrap_or_else(|_| unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) })
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            if code >= 0 && lparam != 0 {
                let ki = &*(lparam as *const KBDLLHOOKSTRUCT);
                if ki.flags & LLKHF_INJECTED == 0
                    || ki.dwExtraInfo != super::keymap_display::TETHERLY_WIN_INJECTED_MAGIC
                {
                    let ev = wparam as u32;
                    let vk = ki.vkCode as u16;
                    let armed = MOUSE_RELAY.load(Ordering::Acquire);
                    if matches!(ev, WM_KEYDOWN | WM_SYSKEYDOWN) {
                        let already_down = (vk as usize) < 256
                            && SWALLOWED_KEYS[vk as usize].load(Ordering::SeqCst);
                        if armed && !already_down {
                            let has_ctrl = SWALLOWED_KEYS[0x11].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA2].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA3].load(Ordering::SeqCst)
                                || GetAsyncKeyState(0x11) < 0;
                            let has_alt = SWALLOWED_KEYS[0x12].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA4].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA5].load(Ordering::SeqCst)
                                || (ki.flags & LLKHF_ALTDOWN != 0);
                            let has_shift = SWALLOWED_KEYS[0x10].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA0].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA1].load(Ordering::SeqCst)
                                || GetAsyncKeyState(0x10) < 0;
                            let has_win = SWALLOWED_KEYS[0x5B].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0x5C].load(Ordering::SeqCst)
                                || GetAsyncKeyState(0x5B) < 0
                                || GetAsyncKeyState(0x5C) < 0;

                            let mut mod_bits = 0u8;
                            if has_ctrl {
                                mod_bits |= super::hotkeys::MOD_BIT_CTRL;
                            }
                            if has_alt {
                                mod_bits |= super::hotkeys::MOD_BIT_ALT;
                            }
                            if has_shift {
                                mod_bits |= super::hotkeys::MOD_BIT_SHIFT;
                            }
                            if has_win {
                                mod_bits |= super::hotkeys::MOD_BIT_META;
                            }
                            if let Some(action_id) =
                                super::hotkeys::match_hotkey_lockfree(mod_bits, vk)
                            {
                                if (vk as usize) < 256 {
                                    SWALLOWED_KEYS[vk as usize].store(true, Ordering::SeqCst);
                                }
                                if action_id == super::hotkeys::HOTKEY_ID_EMERGENCY_RECLAIM {
                                    MOUSE_RELAY.store(false, Ordering::SeqCst);
                                    hook_move_state::clear_baseline();
                                    system_cursor::restore_async();
                                    push(RawInput::EmergencyEscape);
                                    flush_swallowed_keys();
                                } else {
                                    push(RawInput::Hotkey { action_id });
                                }
                                return 1;
                            }
                        }
                        // Emergency disarm failsafe:
                        // 1) Triple-tap Esc (<400ms interval, non-autorepeat)
                        // 2) Ctrl+Win+Esc immediate disarm
                        if armed && vk == 0x1B && !already_down {
                            static LAST_ESC_MS: std::sync::atomic::AtomicU64 =
                                std::sync::atomic::AtomicU64::new(0);
                            static ESC_TAP_COUNT: std::sync::atomic::AtomicU32 =
                                std::sync::atomic::AtomicU32::new(0);
                            let now = now_mono_ms();
                            let prev = LAST_ESC_MS.swap(now, Ordering::SeqCst);
                            let has_ctrl = SWALLOWED_KEYS[0x11].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA2].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA3].load(Ordering::SeqCst)
                                || GetAsyncKeyState(0x11) < 0;
                            let has_alt = SWALLOWED_KEYS[0x12].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA4].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0xA5].load(Ordering::SeqCst)
                                || (ki.flags & LLKHF_ALTDOWN != 0);
                            let has_win = SWALLOWED_KEYS[0x5B].load(Ordering::SeqCst)
                                || SWALLOWED_KEYS[0x5C].load(Ordering::SeqCst)
                                || GetAsyncKeyState(0x5B) < 0
                                || GetAsyncKeyState(0x5C) < 0;
                            let is_combo = has_ctrl && has_win && !has_alt;
                            let is_triple_tap = if now.saturating_sub(prev) < 400 {
                                ESC_TAP_COUNT.fetch_add(1, Ordering::SeqCst) + 1 >= 3
                            } else {
                                ESC_TAP_COUNT.store(1, Ordering::SeqCst);
                                false
                            };
                            if is_combo || is_triple_tap {
                                ESC_TAP_COUNT.store(0, Ordering::SeqCst);
                                MOUSE_RELAY.store(false, Ordering::SeqCst);
                                hook_move_state::clear_baseline();
                                system_cursor::restore_async();
                                push(RawInput::EmergencyEscape);
                                flush_swallowed_keys();
                                return 1;
                            }
                        }
                        if armed {
                            if (vk as usize) < 256 {
                                SWALLOWED_KEYS[vk as usize].store(true, Ordering::SeqCst);
                            }
                            push(RawInput::Key {
                                code: vk,
                                down: true,
                            });
                            return 1;
                        }
                    } else if matches!(ev, WM_KEYUP | WM_SYSKEYUP) {
                        let was_swallowed = (vk as usize) < 256
                            && SWALLOWED_KEYS[vk as usize].swap(false, Ordering::SeqCst);
                        if armed {
                            push(RawInput::Key {
                                code: vk,
                                down: false,
                            });
                            if was_swallowed {
                                return 1;
                            }
                        }
                    }
                }
            }
            CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
        }))
        .unwrap_or_else(|_| unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) })
    }

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u32, String>>();
    if let Err(e) = std::thread::Builder::new()
        .name("tetherly-input-hooks".into())
        .spawn(move || unsafe {
            HOOK_TX.with(|cell| {
                *cell.borrow_mut() = Some(tx);
            });
            // Real-time priority + lock-free hook ring prevent high-CPU pointer stutter.
            if !promote_current_thread_realtime_input() {
                tracing::debug!("input hook thread: realtime/priority lift declined");
            }
            let mouse_proc_fn: HOOKPROC = Some(mouse_proc);
            let keyboard_proc_fn: HOOKPROC = Some(keyboard_proc);
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, mouse_proc_fn, std::ptr::null_mut(), 0);
            let mut keyboard: HHOOK = std::ptr::null_mut();
            if mouse.is_null() {
                HOOK_TX.with(|cell| {
                    *cell.borrow_mut() = None;
                });
                HOOKS_ACTIVE.store(false, Ordering::SeqCst);
                let _ = ready_tx.send(Err("SetWindowsHookExW(mouse) failed".into()));
                return;
            }
            let _ = system_cursor::create_shield_window();
            let mut registered_hotkey_ids: Vec<i32> = Vec::new();
            let reload_win32_hotkeys = |registered_ids: &mut Vec<i32>| {
                for id in registered_ids.drain(..) {
                    UnregisterHotKey(std::ptr::null_mut(), id);
                }
                if super::hotkeys::is_hotkeys_suspended() {
                    super::hotkeys::set_hotkey_registration_conflicts(Vec::new());
                    return;
                }
                let mut conflicts = Vec::new();
                for entry in super::hotkeys::active_compiled_hotkeys() {
                    if entry.action_id == super::hotkeys::HOTKEY_ID_EMERGENCY_RECLAIM {
                        continue;
                    }
                    let mut fs_mods = MOD_NOREPEAT;
                    if entry.parsed.mods & super::hotkeys::MOD_BIT_CTRL != 0 {
                        fs_mods |= MOD_CONTROL;
                    }
                    if entry.parsed.mods & super::hotkeys::MOD_BIT_ALT != 0 {
                        fs_mods |= MOD_ALT;
                    }
                    if entry.parsed.mods & super::hotkeys::MOD_BIT_SHIFT != 0 {
                        fs_mods |= MOD_SHIFT;
                    }
                    if entry.parsed.mods & super::hotkeys::MOD_BIT_META != 0 {
                        fs_mods |= MOD_WIN;
                    }
                    let ok = RegisterHotKey(
                        std::ptr::null_mut(),
                        entry.action_id as i32,
                        fs_mods,
                        entry.parsed.vk as u32,
                    );
                    if ok != 0 {
                        registered_ids.push(entry.action_id as i32);
                    } else {
                        let err = GetLastError();
                        let reason = if err == 1409 {
                            "已被其他应用占用".to_string()
                        } else {
                            format!("Win32 RegisterHotKey 失败 (err={err})")
                        };
                        conflicts.push(super::hotkeys::HotkeyRegConflict {
                            action_id: entry.action_id,
                            action: entry.action_name,
                            chord: entry.chord_str,
                            reason,
                        });
                    }
                }
                super::hotkeys::set_hotkey_registration_conflicts(conflicts);
            };
            reload_win32_hotkeys(&mut registered_hotkey_ids);
            let _ = ready_tx.send(Ok(GetCurrentThreadId()));

            let mut msg = MSG {
                hwnd: std::ptr::null_mut(),
                message: 0,
                wParam: 0,
                lParam: 0,
                time: 0,
                pt: POINT { x: 0, y: 0 },
            };
            loop {
                // 0 = WM_QUIT, -1 = error: both end the pump.
                if GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) <= 0 {
                    break;
                }
                if !msg.hwnd.is_null() {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    continue;
                }
                match msg.message {
                    WM_HOTKEY => {
                        if !MOUSE_RELAY.load(Ordering::Acquire)
                            && !super::hotkeys::is_hotkeys_suspended()
                        {
                            let action_id = msg.wParam as u16;
                            if action_id != 0 {
                                push(RawInput::Hotkey { action_id });
                            }
                        }
                    }
                    WM_HOOK_HOTKEYS_RELOAD => {
                        reload_win32_hotkeys(&mut registered_hotkey_ids);
                    }
                    WM_HOOK_KB_ON => {
                        refresh_win_hook_screen_size();
                        hook_wheel_state::clear();
                        // Remote seat: install WH_KEYBOARD_LL BEFORE enabling
                        // MOUSE_RELAY so a failed hook install never leaves
                        // physical input/cursor stranded.
                        if keyboard.is_null() {
                            keyboard = SetWindowsHookExW(
                                WH_KEYBOARD_LL,
                                keyboard_proc_fn,
                                std::ptr::null_mut(),
                                0,
                            );
                        }
                        if keyboard.is_null() {
                            let err = GetLastError();
                            tracing::warn!(
                                err,
                                "SetWindowsHookExW(keyboard) failed; keeping MOUSE_RELAY disabled"
                            );
                            MOUSE_RELAY.store(false, Ordering::SeqCst);
                            system_cursor::restore_async();
                        } else {
                            MOUSE_RELAY.store(true, Ordering::SeqCst);
                        }
                    }
                    WM_HOOK_KB_OFF => {
                        // Local seat: pass everything through again, and flush
                        // key-ups for any keys still held on the remote seat.
                        MOUSE_RELAY.store(false, Ordering::SeqCst);
                        hook_move_state::clear_baseline();
                        hook_wheel_state::clear();
                        flush_swallowed_keys();
                        if !keyboard.is_null() {
                            UnhookWindowsHookEx(keyboard);
                            keyboard = std::ptr::null_mut();
                        }
                    }
                    _ => {}
                }
            }
            for id in registered_hotkey_ids.drain(..) {
                UnregisterHotKey(std::ptr::null_mut(), id);
            }
            flush_swallowed_keys();
            system_cursor::destroy_shield_window();
            if !keyboard.is_null() {
                UnhookWindowsHookEx(keyboard);
            }
            UnhookWindowsHookEx(mouse);
            HOOK_TX.with(|cell| {
                *cell.borrow_mut() = None;
            });
            HOOKS_ACTIVE.store(false, Ordering::SeqCst);
        })
    {
        HOOKS_ACTIVE.store(false, Ordering::SeqCst);
        return Err(CoreError::Json(format!("spawn input hooks: {e}")));
    }

    let thread_id = match ready_rx.recv() {
        Ok(Ok(id)) => id,
        Ok(Err(msg)) => {
            HOOKS_ACTIVE.store(false, Ordering::SeqCst);
            return Err(CoreError::Json(msg));
        }
        Err(e) => {
            HOOKS_ACTIVE.store(false, Ordering::SeqCst);
            return Err(CoreError::Json(format!("input hook thread: {e}")));
        }
    };
    Ok(HookControl { thread_id })
}
