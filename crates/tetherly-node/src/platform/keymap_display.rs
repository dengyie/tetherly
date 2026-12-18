// SPDX-License-Identifier: Apache-2.0 OR MIT

/// Deskflow bogus-motion filter (MSWindowsComputer::onMouseMove
/// `bogusZoneSize`): on the Windows hook the delta baseline is anchored at
/// screen center by the roaming recenter, so a delta spanning roughly the
/// center-to-edge distance cannot be a hand motion — it is the leaked
/// displacement of a cursor warp racing the hook FIFO (an in-flight
/// pre-warp event consumed after the echo anchored the baseline at
/// center). Deskflow drops motion beyond the center-to-edge distance
/// minus a 10px tolerance.
///
/// v0.2.26: applied on the macOS tap as well. The macOS tap reads raw
/// CGEvent deltas, but a WARP's echo event carries exactly such a
/// displacement as its raw delta; the settle-counter (Root-fix F) only
/// covers the first few post-warp events inside its 250ms marker window,
/// and an echo that surfaces after that fed the roaming engine a "fast
/// push" that instantly re-crossed the shared edge (production:
/// ghost-controller bounce loop, rescue docked inside the redundancy
/// band, Windows target's physical mouse swallowed every ~13s).
///
/// §239: whether the macOS tap reports a physical button edge to the
/// engine. Armed (seat remote) every button is forwarded; on the local seat
/// the left button still is, so the cross-screen file drag sees the press
/// that starts it (`drag_handoff_on_lmb`; `drive_input_button` is a no-op
/// for local seats otherwise). Windows' hook reports buttons in both seats.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn tap_reports_button(mask: u8, armed: bool) -> bool {
    armed || mask & tetherly_core::BTN_LEFT != 0
}

/// Returns true when the delta must be dropped (zeroed) as bogus.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn hook_delta_is_bogus(dx: i32, dy: i32, width: i32, height: i32) -> bool {
    let (w, h) = (width.max(1), height.max(1));
    let bogus_zone = (w.min(h) / 14).clamp(10, 64);
    let (cx, cy) = (w / 2, h / 2);
    let bogus_x = if dx > 0 {
        dx.saturating_add(bogus_zone) > w - cx
    } else {
        dx.saturating_neg().saturating_add(bogus_zone) > cx
    };
    let bogus_y = if dy > 0 {
        dy.saturating_add(bogus_zone) > h - cy
    } else {
        dy.saturating_neg().saturating_add(bogus_zone) > cy
    };
    bogus_x || bogus_y
}

/// Tag attached to Tetherly's own `SendInput` events on Windows (`"TETH"`),
/// allowing low-level hooks to filter out self-injected events without dropping
/// input synthesized by third-party accessibility or mouse drivers.
#[cfg(windows)]
pub(crate) const TETHERLY_WIN_INJECTED_MAGIC: usize = 0x5445_5448;

#[cfg(windows)]
pub(super) fn make_mouse_input(
    flags: u32,
    dx: i32,
    dy: i32,
    mouse_data: u32,
) -> windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEINPUT,
    };
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: TETHERLY_WIN_INJECTED_MAGIC,
            },
        },
    }
}

#[cfg(windows)]
pub(super) fn send_win_inputs(
    inputs: &mut [windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT],
) -> u32 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT};
    if inputs.is_empty() {
        return 0;
    }
    unsafe {
        let sent = SendInput(
            inputs.len() as u32,
            inputs.as_mut_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
        if sent == 0 {
            let err = windows_sys::Win32::Foundation::GetLastError();
            tracing::warn!(
                count = inputs.len(),
                err,
                "SendInput failed to inject input batch"
            );
        } else if sent < inputs.len() as u32 {
            let err = windows_sys::Win32::Foundation::GetLastError();
            tracing::warn!(
                count = inputs.len(),
                sent,
                err,
                "SendInput partially injected input batch"
            );
        }
        sent
    }
}

// ---------------------------------------------------------------------------
// SystemInputCapture — low-level hooks on the controller side
// ---------------------------------------------------------------------------

/// One raw local input observation from the hook thread. Mouse coordinates
/// are physical pixels; keys are Win32 virtual-key codes.
///
/// Defined on every platform: the Linux `start_input_hooks` stub keeps the
/// same signature as the real Windows/macOS hooks, so callers and the lib
/// re-export compile unchanged on targets without hook support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawInput {
    Move {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
    },
    Button {
        mask: u8,
        down: bool,
    },
    Wheel {
        dx: i16,
        dy: i16,
    },
    Key {
        code: u16,
        down: bool,
    },
    /// Four-finger swipe on the LOCAL trackpad, observed while this node is
    /// controlling a remote desktop.
    ///
    /// Horizontal: forwarded as the remote's app switch (Alt+Tab on a
    /// Windows target). `direction`: -1 = fingers moved left (next window),
    /// 1 = fingers moved right (previous window) — the same
    /// content-follows-fingers convention macOS Spaces uses.
    ///
    /// Vertical: forwarded as the remote's Task View toggle
    /// (`direction: 0` — direction-agnostic; Win+Tab on a Windows target,
    /// swipe again to dismiss, mirroring Mission Control's toggle).
    GestureSwipe {
        direction: i8,
    },
    EmergencyEscape,
    Hotkey {
        action_id: u16,
    },
}

/// Bidirectional macOS CGKeyCode ↔ Win32 Virtual-Key mapping table.
pub const MAC_TO_WIN_KEYS: &[(u16, u16)] = &[
    (0x00, 0x41), // A
    (0x01, 0x53), // S
    (0x02, 0x44), // D
    (0x03, 0x46), // F
    (0x04, 0x48), // H
    (0x05, 0x47), // G
    (0x06, 0x5A), // Z
    (0x07, 0x58), // X
    (0x08, 0x43), // C
    (0x09, 0x56), // V
    (0x0A, 0xE2), // Section / ISO key (§ / ±) -> VK_OEM_102
    (0x0B, 0x42), // B
    (0x0C, 0x51), // Q
    (0x0D, 0x57), // W
    (0x0E, 0x45), // E
    (0x0F, 0x52), // R
    (0x10, 0x59), // Y
    (0x11, 0x54), // T
    (0x12, 0x31), // 1
    (0x13, 0x32), // 2
    (0x14, 0x33), // 3
    (0x15, 0x34), // 4
    (0x16, 0x36), // 6
    (0x17, 0x35), // 5
    (0x18, 0xBB), // = (VK_OEM_PLUS)
    (0x19, 0x39), // 9
    (0x1A, 0x37), // 7
    (0x1B, 0xBD), // - (VK_OEM_MINUS)
    (0x1C, 0x38), // 8
    (0x1D, 0x30), // 0
    (0x1E, 0xDD), // ] (VK_OEM_6)
    (0x1F, 0x4F), // O
    (0x20, 0x55), // U
    (0x21, 0xDB), // [ (VK_OEM_4)
    (0x22, 0x49), // I
    (0x23, 0x50), // P
    (0x24, 0x0D), // Return / Enter
    (0x25, 0x4C), // L
    (0x26, 0x4A), // J
    (0x27, 0xDE), // ' (VK_OEM_7)
    (0x28, 0x4B), // K
    (0x29, 0xBA), // ; (VK_OEM_1)
    (0x2A, 0xDC), // \ (VK_OEM_5)
    (0x2B, 0xBC), // , (VK_OEM_COMMA)
    (0x2C, 0xBF), // / (VK_OEM_2)
    (0x2D, 0x4E), // N
    (0x2E, 0x4D), // M
    (0x2F, 0xBE), // . (VK_OEM_PERIOD)
    (0x30, 0x09), // Tab
    (0x31, 0x20), // Space
    (0x32, 0xC0), // ` (VK_OEM_3)
    (0x33, 0x08), // Backspace (Delete)
    (0x35, 0x1B), // Escape
    (0x36, 0x5C), // Right Command -> VK_RWIN
    (0x37, 0x5B), // Left Command -> VK_LWIN
    (0x38, 0xA0), // Left Shift -> VK_LSHIFT
    (0x39, 0x14), // Caps Lock -> VK_CAPITAL
    (0x3A, 0xA4), // Left Option -> VK_LMENU
    (0x3B, 0xA2), // Left Control -> VK_LCONTROL
    (0x3C, 0xA1), // Right Shift -> VK_RSHIFT
    (0x3D, 0xA5), // Right Option -> VK_RMENU
    (0x3E, 0xA3), // Right Control -> VK_RCONTROL
    (0x40, 0x80), // F17 -> VK_F17
    (0x41, 0x6E), // Keypad Decimal
    (0x43, 0x6A), // Keypad Multiply
    (0x45, 0x6B), // Keypad Add
    (0x47, 0x0C), // Keypad Clear
    (0x4B, 0x6F), // Keypad Divide
    (0x4C, 0x0D), // Keypad Enter
    (0x4E, 0x6D), // Keypad Subtract
    (0x4F, 0x81), // F18 -> VK_F18
    (0x50, 0x82), // F19 -> VK_F19
    (0x51, 0xBB), // Keypad Equals -> VK_OEM_PLUS
    (0x52, 0x60), // Keypad 0
    (0x53, 0x61), // Keypad 1
    (0x54, 0x62), // Keypad 2
    (0x55, 0x63), // Keypad 3
    (0x56, 0x64), // Keypad 4
    (0x57, 0x65), // Keypad 5
    (0x58, 0x66), // Keypad 6
    (0x59, 0x67), // Keypad 7
    (0x5A, 0x83), // F20 -> VK_F20
    (0x5B, 0x68), // Keypad 8
    (0x5C, 0x69), // Keypad 9
    (0x60, 0x74), // F5
    (0x61, 0x75), // F6
    (0x62, 0x76), // F7
    (0x63, 0x72), // F3
    (0x64, 0x77), // F8
    (0x65, 0x78), // F9
    (0x67, 0x7A), // F11
    (0x69, 0x7C), // F13
    (0x6A, 0x7F), // F16 -> VK_F16
    (0x6B, 0x7D), // F14
    (0x6D, 0x79), // F10
    (0x6F, 0x7B), // F12
    (0x71, 0x7E), // F15
    (0x72, 0x2F), // Help
    (0x73, 0x24), // Home
    (0x74, 0x21), // PageUp
    (0x75, 0x2E), // Forward Delete
    (0x76, 0x73), // F4
    (0x77, 0x23), // End
    (0x78, 0x71), // F2
    (0x79, 0x22), // PageDown
    (0x7A, 0x70), // F1
    (0x7B, 0x25), // Left Arrow
    (0x7C, 0x27), // Right Arrow
    (0x7D, 0x28), // Down Arrow
    (0x7E, 0x26), // Up Arrow
];

pub fn mac_keycode_to_win_vk(mac_code: u16) -> Option<u16> {
    for &(mac, vk) in MAC_TO_WIN_KEYS {
        if mac == mac_code {
            return Some(vk);
        }
    }
    None
}

/// What the HID tap's keyboard branches must do with a physical key event
/// while capture is ARMED. Pure decision — the tap closure only executes it
/// — so the matrix (mapped/unmapped × KeyDown/KeyUp/FlagsChanged) is unit
/// testable without CGEvent infrastructure.
///
/// Swallowing an unmapped key (Fn/globe 0x3F etc.) strands its press state
/// locally: the observed production failure was a stuck `MaskSecondaryFn`
/// latch in CGEventSource after a roam (the tap is a `Default`-option tap,
/// so a swallowed FlagsChanged never reaches the OS). Unmapped keys are
/// local-only by definition — pass them through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmedKeyDecision {
    /// Forward to the peer as `RawInput::Key { vk, down }` and swallow locally.
    Forward { vk: u16 },
    /// No cross-end semantics: let the OS see the event untouched.
    PassThrough,
}

pub fn armed_key_decision(mac_code: u16) -> ArmedKeyDecision {
    match mac_keycode_to_win_vk(mac_code) {
        Some(vk) => ArmedKeyDecision::Forward { vk },
        None => ArmedKeyDecision::PassThrough,
    }
}

pub fn win_vk_to_mac_keycode(vk_code: u16) -> Option<u16> {
    match vk_code {
        0x10 => return Some(0x38), // VK_SHIFT -> Left Shift
        0x11 => return Some(0x3B), // VK_CONTROL -> Left Control
        0x12 => return Some(0x3A), // VK_MENU (Alt) -> Left Option
        0x13 => return Some(0x71), // VK_PAUSE -> F15 (macOS PC Pause/Break)
        0x2C => return Some(0x69), // VK_SNAPSHOT (PrintScreen) -> F13 (macOS PC PrintScreen)
        0x2D => return Some(0x72), // VK_INSERT -> kVK_Help (macOS PC Insert)
        0x5D => return Some(0x6E), // VK_APPS (ContextMenu) -> kVK_PC_ContextMenu
        0x90 => return Some(0x47), // VK_NUMLOCK -> Keypad Clear (macOS PC NumLock)
        0x91 => return Some(0x6B), // VK_SCROLL (ScrollLock) -> F14 (macOS PC ScrollLock)
        0x92 => return Some(0x51), // VK_OEM_NEC_EQUAL -> Keypad Equals
        0xAD => return Some(0x4A), // VK_VOLUME_MUTE -> kVK_Mute
        0xAE => return Some(0x49), // VK_VOLUME_DOWN -> kVK_VolumeDown
        0xAF => return Some(0x48), // VK_VOLUME_UP -> kVK_VolumeUp
        0xDC => return Some(0x2A), // VK_OEM_5 (\) -> kVK_ANSI_Backslash
        0xE2 => return Some(0x0A), // VK_OEM_102 (IntlBackslash) -> ISO Section
        _ => {}
    }
    for &(mac, vk) in MAC_TO_WIN_KEYS {
        if vk == vk_code {
            return Some(mac);
        }
    }
    None
}

/// Current cursor position in physical pixels. Verification helper for the
/// injection chain (the probe asserts the OS cursor actually moved).
#[cfg(windows)]
pub fn cursor_pos() -> (i32, i32) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut pt = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut pt) };
    (pt.x, pt.y)
}

#[cfg(target_os = "macos")]
pub fn cursor_pos() -> (i32, i32) {
    if let Some(ev) = objc2_core_graphics::CGEvent::new(None) {
        let pt = objc2_core_graphics::CGEvent::location(Some(&ev));
        (pt.x as i32, pt.y as i32)
    } else {
        (0, 0)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn cursor_pos() -> (i32, i32) {
    (0, 0)
}

#[cfg(windows)]
fn screen_size_uncached() -> (i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

#[cfg(target_os = "macos")]
fn screen_size_uncached() -> (i32, i32) {
    let main_id = objc2_core_graphics::CGMainDisplayID();
    let bounds = objc2_core_graphics::CGDisplayBounds(main_id);
    let w = bounds.size.width as i32;
    let h = bounds.size.height as i32;
    (w.max(1), h.max(1))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn screen_size_uncached() -> (i32, i32) {
    (1920, 1080)
}

#[allow(dead_code)]
static CURSOR_BASELINE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[allow(dead_code)]
pub(crate) fn bump_cursor_baseline_epoch() -> u64 {
    CURSOR_BASELINE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}

#[allow(dead_code)]
pub(crate) fn cursor_baseline_epoch() -> u64 {
    CURSOR_BASELINE_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

#[inline]
fn pack_i32_pair(a: i32, b: i32) -> u64 {
    (((a as u32) as u64) << 32) | ((b as u32) as u64)
}

#[inline]
fn unpack_i32_pair(packed: u64) -> (i32, i32) {
    (
        (packed >> 32) as u32 as i32,
        (packed & 0xFFFF_FFFF) as u32 as i32,
    )
}

static CACHED_SCREEN_PACKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CACHED_VIRT_ORIGIN_PACKED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static CACHED_VIRT_SIZE_PACKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub fn virtual_desktop_bounds() -> (i32, i32, i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

#[cfg(target_os = "macos")]
pub(super) fn active_display_ids() -> Vec<objc2_core_graphics::CGDirectDisplayID> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C-unwind" {
        fn CGGetActiveDisplayList(
            max_displays: u32,
            active_displays: *mut objc2_core_graphics::CGDirectDisplayID,
            display_count: *mut u32,
        ) -> i32;
    }
    let mut count: u32 = 0;
    let mut ids: Vec<objc2_core_graphics::CGDirectDisplayID> = Vec::new();
    let err = unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) };
    if err == 0 && count > 0 {
        ids.resize(count as usize, 0);
        let mut actual: u32 = 0;
        let err2 = unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut actual) };
        if err2 == 0 && actual > 0 {
            ids.truncate(actual as usize);
        } else {
            ids.clear();
        }
    }
    ids
}

#[cfg(target_os = "macos")]
pub fn virtual_desktop_bounds() -> (i32, i32, i32, i32) {
    let ids = active_display_ids();
    let main_id = objc2_core_graphics::CGMainDisplayID();
    if ids.is_empty() {
        let b = objc2_core_graphics::CGDisplayBounds(main_id);
        return (
            b.origin.x.floor() as i32,
            b.origin.y.floor() as i32,
            b.size.width.round().max(1.0) as i32,
            b.size.height.round().max(1.0) as i32,
        );
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for id in ids {
        let b = objc2_core_graphics::CGDisplayBounds(id);
        if b.size.width <= 0.0 || b.size.height <= 0.0 {
            continue;
        }
        min_x = min_x.min(b.origin.x);
        min_y = min_y.min(b.origin.y);
        max_x = max_x.max(b.origin.x + b.size.width);
        max_y = max_y.max(b.origin.y + b.size.height);
    }
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        let b = objc2_core_graphics::CGDisplayBounds(main_id);
        return (
            b.origin.x.floor() as i32,
            b.origin.y.floor() as i32,
            b.size.width.round().max(1.0) as i32,
            b.size.height.round().max(1.0) as i32,
        );
    }
    (
        min_x.floor() as i32,
        min_y.floor() as i32,
        (max_x - min_x).round().max(1.0) as i32,
        (max_y - min_y).round().max(1.0) as i32,
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn virtual_desktop_bounds() -> (i32, i32, i32, i32) {
    (0, 0, 1920, 1080)
}

fn store_cached_display_metrics(primary: (i32, i32), virt: (i32, i32, i32, i32)) {
    use std::sync::atomic::Ordering;
    CACHED_SCREEN_PACKED.store(pack_i32_pair(primary.0, primary.1), Ordering::Release);
    CACHED_VIRT_ORIGIN_PACKED.store(pack_i32_pair(virt.0, virt.1), Ordering::Release);
    CACHED_VIRT_SIZE_PACKED.store(
        pack_i32_pair(virt.2.max(1), virt.3.max(1)),
        Ordering::Release,
    );
}

/// Lock-free read of the last cached primary-monitor `(width, height)`,
/// falling back to `screen_size()` before the cache has been populated.
/// Safe inside real-time input callbacks such as macOS `CGEventTap`.
pub fn cached_screen_size() -> (i32, i32) {
    use std::sync::atomic::Ordering;
    let (w, h) = unpack_i32_pair(CACHED_SCREEN_PACKED.load(Ordering::Acquire));
    if w > 0 && h > 0 {
        (w, h)
    } else {
        screen_size()
    }
}

/// Lock-free read of the last cached virtual desktop `(origin_x, origin_y, width, height)`.
/// Falls back to `virtual_desktop_bounds()` before the cache has been populated.
pub fn cached_virtual_desktop_bounds() -> (i32, i32, i32, i32) {
    use std::sync::atomic::Ordering;
    let (vw, vh) = unpack_i32_pair(CACHED_VIRT_SIZE_PACKED.load(Ordering::Acquire));
    if vw > 0 && vh > 0 {
        let (vx, vy) = unpack_i32_pair(CACHED_VIRT_ORIGIN_PACKED.load(Ordering::Acquire));
        (vx, vy, vw, vh)
    } else {
        let _ = screen_size();
        let (vw, vh) = unpack_i32_pair(CACHED_VIRT_SIZE_PACKED.load(Ordering::Acquire));
        if vw > 0 && vh > 0 {
            let (vx, vy) = unpack_i32_pair(CACHED_VIRT_ORIGIN_PACKED.load(Ordering::Acquire));
            (vx, vy, vw, vh)
        } else {
            virtual_desktop_bounds()
        }
    }
}

/// Primary-monitor size in pixels, cached briefly (2s TTL) so 1000 Hz mouse
/// capture/inject loops do not execute `GetSystemMetrics` / `CGDisplayBounds`
/// thousands of times per second.
pub fn screen_size() -> (i32, i32) {
    screen_size_inner(false)
}

/// Immediately refresh the cached primary-monitor size (used on `WM_DISPLAYCHANGE` / `WM_DPICHANGED`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn refresh_screen_size() -> (i32, i32) {
    screen_size_inner(true)
}

fn screen_size_inner(force: bool) -> (i32, i32) {
    struct ScreenCacheEntry {
        primary: (i32, i32),
        virt: (i32, i32, i32, i32),
        updated_at: std::time::Instant,
    }
    const TTL: std::time::Duration = std::time::Duration::from_secs(2);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<ScreenCacheEntry>> =
        std::sync::OnceLock::new();
    let cell = CACHE.get_or_init(|| {
        let initial = screen_size_uncached();
        let initial_virt = virtual_desktop_bounds();
        store_cached_display_metrics(initial, initial_virt);
        std::sync::Mutex::new(ScreenCacheEntry {
            primary: initial,
            virt: initial_virt,
            updated_at: std::time::Instant::now(),
        })
    });
    if let Ok(mut guard) = cell.lock() {
        let now = std::time::Instant::now();
        if force
            || now.duration_since(guard.updated_at) >= TTL
            || guard.primary.0 <= 0
            || guard.primary.1 <= 0
            || guard.virt.2 <= 0
            || guard.virt.3 <= 0
        {
            let fresh = screen_size_uncached();
            let fresh_virt = virtual_desktop_bounds();
            store_cached_display_metrics(fresh, fresh_virt);
            *guard = ScreenCacheEntry {
                primary: fresh,
                virt: fresh_virt,
                updated_at: now,
            };
        }
        return guard.primary;
    }
    let fresh = screen_size_uncached();
    let fresh_virt = virtual_desktop_bounds();
    store_cached_display_metrics(fresh, fresh_virt);
    fresh
}

/// Primary-display geometry for the spatial topology (§221): logical
/// `(width, height)` in the same coordinate space `cursor_pos` /
/// `screen_size` use, plus the backing scale when the OS exposes it.
/// `None` when the platform cannot say (headless / no display server), so
/// callers keep whatever the layout file holds instead of adopting a bogus
/// 1×1 rectangle.
#[cfg(windows)]
pub fn local_display_probe() -> Option<(u32, u32, Option<f32>)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
    let (w, h) = screen_size();
    if !(w > 0 && h > 0) {
        return None;
    }
    let scale = unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut dpi_x: u32 = 0;
        let mut dpi_y: u32 = 0;
        let dpi = if !hmon.is_null()
            && GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0
            && dpi_x > 0
        {
            dpi_x
        } else {
            GetDpiForSystem()
        };
        (dpi > 0).then_some(dpi as f32 / 96.0)
    };
    Some((w as u32, h as u32, scale))
}

#[cfg(target_os = "macos")]
pub fn local_display_probe() -> Option<(u32, u32, Option<f32>)> {
    let main_id = objc2_core_graphics::CGMainDisplayID();
    let bounds = objc2_core_graphics::CGDisplayBounds(main_id);
    let w = bounds.size.width;
    let h = bounds.size.height;
    if !(w >= 1.0 && h >= 1.0) {
        return None;
    }
    let px_w = if let Some(mode) = objc2_core_graphics::CGDisplayCopyDisplayMode(main_id) {
        let mw = objc2_core_graphics::CGDisplayMode::pixel_width(Some(&mode));
        if mw > 0 {
            mw as f64
        } else {
            objc2_core_graphics::CGDisplayPixelsWide(main_id) as f64
        }
    } else {
        objc2_core_graphics::CGDisplayPixelsWide(main_id) as f64
    };
    let scale = (px_w > 0.0).then_some((px_w / w) as f32);
    Some((w as u32, h as u32, scale))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn local_display_probe() -> Option<(u32, u32, Option<f32>)> {
    None
}

/// Smooth-wheel sub-detent accumulator (Windows hook, §176).
///
/// Product decision 2026-11-20: smooth (high-resolution) wheel scrolling IS
/// a product promise — a precision wheel / trackpad emits WM_MOUSEWHEEL
/// events with |raw| < WHEEL_DELTA (120) that the previous per-event
/// `raw / 120` integer division dropped entirely, so fine scrolling did
/// nothing until a full detent arrived in ONE event. The accumulator adds
/// each raw delta into a running remainder and emits whole detents as
/// wheel lines the moment the running total crosses ±120, preserving the
/// direction and never inventing a detent from noise in a single event
/// (the emitted unit count is still an integer; only the TIMING changed —
/// sub-detent motion now accumulates across events instead of being
/// discarded). Pure and stateless so it is unit-testable on every
/// platform; the Windows hook holds the remainder in `hook_wheel_state`
/// thread-local (LL wheel events all arrive on the one hook thread, same
/// single-thread discipline as `hook_move_state`).
// Non-Windows builds reference these only from the unit tests.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WHEEL_DELTA: i32 = 120;

/// Add `raw` (the WM_MOUSEWHEEL/HWHEEL mouseData high word, in raw
/// WHEEL_DELTA units) to the axis remainder; return the whole detents that
/// became deliverable with this event (sign-preserving, may be 0).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn wheel_accumulate(remainder: &mut i32, raw: i32) -> i16 {
    // Saturate against absurd accumulations rather than wrapping: i16
    // lines out of a single event cannot overflow a i32 remainder, but a
    // hostile stream of tiny deltas must not drift the remainder toward
    // INT_MAX either — clamping at one screenful of detents is far beyond
    // any physical wheel.
    let next = remainder
        .saturating_add(raw)
        .clamp(-32 * WHEEL_DELTA, 32 * WHEEL_DELTA);
    // Truncated division (not euclid): the remainder must keep the sign of
    // the pending direction, so a -15 event holds -15 and does NOT emit
    // (euclid's floor division would emit -1 immediately and park +105).
    // A line emits exactly when the running total reaches ±120.
    let lines = next / WHEEL_DELTA;
    *remainder = next % WHEEL_DELTA;
    lines.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// Extract the signed 16-bit high word of `MSLLHOOKSTRUCT::mouseData` (`u32`)
/// for `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL`. Direct `(mouseData >> 16) as i32`
/// zero-extends negative deltas (`0xFF88_0000` = `-120` becomes `+65416`),
/// reversing downward scroll into maximum upward scroll!
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn mouse_data_high_word_signed(mouse_data: u32) -> i32 {
    ((mouse_data >> 16) as i16) as i32
}

/// Decode `MSLLHOOKSTRUCT::mouseData` high word (`XBUTTON1=1`, `XBUTTON2=2`)
/// for `WM_XBUTTONDOWN` / `WM_XBUTTONUP`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn xbutton_mask(mouse_data: u32) -> Option<u8> {
    match (mouse_data >> 16) as u16 {
        1 => Some(tetherly_core::BTN_X1),
        2 => Some(tetherly_core::BTN_X2),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_vk_to_mac_keycode_covers_extended_and_media_vks() {
        assert_eq!(win_vk_to_mac_keycode(0x2D), Some(0x72)); // Insert -> Help
        assert_eq!(win_vk_to_mac_keycode(0x2C), Some(0x69)); // PrintScreen -> F13
        assert_eq!(win_vk_to_mac_keycode(0x13), Some(0x71)); // Pause -> F15
        assert_eq!(win_vk_to_mac_keycode(0x90), Some(0x47)); // NumLock -> Keypad Clear
        assert_eq!(win_vk_to_mac_keycode(0x91), Some(0x6B)); // ScrollLock -> F14
        assert_eq!(win_vk_to_mac_keycode(0x92), Some(0x51)); // NumpadEqual -> Keypad Equals
        assert_eq!(win_vk_to_mac_keycode(0x5D), Some(0x6E)); // ContextMenu
        for vk in 0x84..=0x87 {
            assert!(
                win_vk_to_mac_keycode(vk).is_none(),
                "VK 0x{vk:02X} (F21-F24) must be unmapped on macOS"
            );
        }
        assert_eq!(win_vk_to_mac_keycode(0xAD), Some(0x4A)); // VolumeMute
        assert_eq!(win_vk_to_mac_keycode(0xAE), Some(0x49)); // VolumeDown
        assert_eq!(win_vk_to_mac_keycode(0xAF), Some(0x48)); // VolumeUp
        assert_eq!(win_vk_to_mac_keycode(0xDC), Some(0x2A)); // VK_OEM_5 -> kVK_ANSI_Backslash
        assert_eq!(win_vk_to_mac_keycode(0xE2), Some(0x0A)); // IntlBackslash -> Section
        assert_eq!(mac_keycode_to_win_vk(0x0A), Some(0xE2)); // Section -> IntlBackslash
        assert_eq!(mac_keycode_to_win_vk(0x2A), Some(0xDC)); // ANSI_Backslash -> VK_OEM_5
                                                             // Existing Fn/globe exclusion stays untouched.
        assert_eq!(mac_keycode_to_win_vk(0x3F), None);
        assert_eq!(mac_keycode_to_win_vk(0x34), None);
    }

    #[test]
    fn win_vk_to_mac_keycode_distinguishes_backslash_and_iso_section() {
        assert_eq!(win_vk_to_mac_keycode(0xDC), Some(0x2A));
        assert_eq!(win_vk_to_mac_keycode(0xE2), Some(0x0A));
        assert!(win_vk_to_mac_keycode(0x84).is_none());
    }

    #[test]
    fn packed_i32_pair_preserves_negative_and_positive_bounds() {
        for (a, b) in [
            (0, 0),
            (1920, 1080),
            (-1920, -1080),
            (-1, i32::MAX),
            (i32::MIN, -1),
        ] {
            assert_eq!(unpack_i32_pair(pack_i32_pair(a, b)), (a, b));
        }
    }

    #[test]
    fn cursor_baseline_epoch_increments_monotonically() {
        let before = cursor_baseline_epoch();
        let bumped = bump_cursor_baseline_epoch();
        assert!(bumped > before);
        assert!(cursor_baseline_epoch() >= bumped);
    }
}
