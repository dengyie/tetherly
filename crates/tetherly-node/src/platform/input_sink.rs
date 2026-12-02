// SPDX-License-Identifier: Apache-2.0 OR MIT
#[cfg(any(windows, target_os = "macos"))]
use super::*;

// ---------------------------------------------------------------------------
// SystemInputSink — real key/mouse injection (controlled side of 45719)
// ---------------------------------------------------------------------------

/// Convert `TIN1` screen units (0..=1000, tenths of a percent) to the absolute
/// coordinates `SendInput` expects (0..=65535 across the primary monitor).
#[cfg(windows)]
pub(super) fn units_to_abs(v: i32) -> i32 {
    v.clamp(0, tetherly_core::SCREEN_UNITS) * 65_535 / tetherly_core::SCREEN_UNITS
}

/// Real injection for the controlled side. `move_abs` receives TIN1 screen
/// units and maps them onto this machine's primary monitor; `key` codes are
/// Win32 virtual-key codes (SSOT §9.5). `mods` is informational: modifier
/// keys arrive as their own key events.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemInputSink;

#[cfg(windows)]
impl tetherly_core::InputSink for SystemInputSink {
    fn move_abs(&mut self, x: i32, y: i32) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos;
        let (w, h) = screen_size();
        // Round to nearest: must mirror the controller engine's rounded
        // norm/denorm, else each round trip truncates in one direction and
        // repeated crossings walk the cursor (production bug).
        let px = (x.clamp(0, tetherly_core::SCREEN_UNITS) as i64 * (w.saturating_sub(1) as i64)
            + tetherly_core::SCREEN_UNITS as i64 / 2)
            / (tetherly_core::SCREEN_UNITS as i64);
        let py = (y.clamp(0, tetherly_core::SCREEN_UNITS) as i64 * (h.saturating_sub(1) as i64)
            + tetherly_core::SCREEN_UNITS as i64 / 2)
            / (tetherly_core::SCREEN_UNITS as i64);
        let (px, py) = (px as i32, py as i32);
        unsafe {
            let _ = SetCursorPos(px, py);
        }
        inject_mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
            units_to_abs(x),
            units_to_abs(y),
            0,
        );
    }

    fn button(&mut self, mask: u8, down: bool) {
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
            _ => return,
        };
        inject_mouse(flags, 0, 0, mouse_data);
    }

    fn wheel(&mut self, dx: i16, dy: i16) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MOUSEEVENTF_HWHEEL, MOUSEEVENTF_WHEEL,
        };
        if dy != 0 {
            let delta = (dy as i32) * 120;
            inject_mouse(MOUSEEVENTF_WHEEL, 0, 0, delta as u32);
        }
        if dx != 0 {
            let delta = (dx as i32) * 120;
            inject_mouse(MOUSEEVENTF_HWHEEL, 0, 0, delta as u32);
        }
    }

    fn key(&mut self, code: u16, down: bool, mods: u8) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
            KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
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
            | 0xA6..=0xB7 => { // Browser keys, Media keys, Launch keys
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            _ => {}
        }
        let scan = unsafe { MapVirtualKeyW(code as u32, 0) } as u16;
        let input = KEYBDINPUT {
            wVk: code,
            wScan: scan,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        };
        unsafe {
            SendInput(
                1,
                [INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 { ki: input },
                }]
                .as_mut_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) const TETHERLY_INJECTED_MAGIC: i64 = 0x5445_5448_4552_4C59; // "TETHERLY" in ASCII

#[cfg(target_os = "macos")]
impl tetherly_core::InputSink for SystemInputSink {
    fn move_abs(&mut self, x: i32, y: i32) {
        use objc2_core_foundation::CGPoint;
        use objc2_core_graphics::{
            CGEvent, CGEventField, CGEventTapLocation, CGEventType, CGMouseButton,
        };

        let (w, h) = screen_size();
        // Round to nearest: must mirror the controller engine's rounded
        // norm/denorm, else each round trip truncates in one direction and
        // repeated crossings walk the cursor (production bug).
        let px = (x.clamp(0, tetherly_core::SCREEN_UNITS) as f64 * (w.saturating_sub(1) as f64)
            / (tetherly_core::SCREEN_UNITS as f64))
            .round();
        let py = (y.clamp(0, tetherly_core::SCREEN_UNITS) as f64 * (h.saturating_sub(1) as f64)
            / (tetherly_core::SCREEN_UNITS as f64))
            .round();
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

        let (ev_type, btn) = match mask {
            m if m & tetherly_core::BTN_LEFT != 0 => (
                if down {
                    CGEventType::LeftMouseDown
                } else {
                    CGEventType::LeftMouseUp
                },
                CGMouseButton::Left,
            ),
            m if m & tetherly_core::BTN_RIGHT != 0 => (
                if down {
                    CGEventType::RightMouseDown
                } else {
                    CGEventType::RightMouseUp
                },
                CGMouseButton::Right,
            ),
            m if m & tetherly_core::BTN_MIDDLE != 0 => (
                if down {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                },
                CGMouseButton::Center,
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
    } else if buttons_down & tetherly_core::BTN_MIDDLE != 0 {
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
}
