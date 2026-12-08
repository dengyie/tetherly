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
impl tetherly_core::InputSink for SystemInputSink {
    fn move_abs(&mut self, x: i32, y: i32) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        };
        let target_rect = if HAS_TARGET_MONITOR_RECT.load(std::sync::atomic::Ordering::Acquire) {
            *TARGET_MONITOR_RECT.lock().expect("target_monitor_rect")
        } else {
            None
        };
        if let Some(mon) = target_rect {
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
            unsafe {
                let _ = SetCursorPos(px, py);
            }
            inject_mouse(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                abs_x,
                abs_y,
                0,
            );
        } else {
            let (w, h) = cached_screen_size();
            // Round to nearest: must mirror the controller engine's rounded
            // norm/denorm, else each round trip truncates in one direction and
            // repeated crossings walk the cursor (production bug).
            let px = (x.clamp(0, tetherly_core::SCREEN_UNITS) as i64
                * (w.saturating_sub(1) as i64)
                + tetherly_core::SCREEN_UNITS as i64 / 2)
                / (tetherly_core::SCREEN_UNITS as i64);
            let py = (y.clamp(0, tetherly_core::SCREEN_UNITS) as i64
                * (h.saturating_sub(1) as i64)
                + tetherly_core::SCREEN_UNITS as i64 / 2)
                / (tetherly_core::SCREEN_UNITS as i64);
            let (px, py) = (px as i32, py as i32);
            inject_mouse(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                pixel_to_abs(px, w),
                pixel_to_abs(py, h),
                0,
            );
        }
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

    fn unicode(&mut self, codepoint: u32) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
            KEYEVENTF_UNICODE,
        };
        let Some(plan) = windows_unicode_plan(codepoint) else {
            return;
        };
        match plan {
            WindowsUnicodePlan::VirtualKey(vk) => {
                self.key(vk, true, 0);
                self.key(vk, false, 0);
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

    fn set_target_monitor_rect(&mut self, rect: Option<(i32, i32, u32, u32)>) {
        let has_rect = rect.is_some();
        *TARGET_MONITOR_RECT.lock().expect("target_monitor_rect") = rect;
        HAS_TARGET_MONITOR_RECT.store(has_rect, std::sync::atomic::Ordering::Release);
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
}
