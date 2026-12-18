// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const std::ffi::c_void) -> bool;
    pub(super) fn CFStringCreateWithCString(
        alloc: *const std::ffi::c_void,
        c_str: *const std::ffi::c_char,
        encoding: u32,
    ) -> *const std::ffi::c_void;
    fn CFDictionaryCreate(
        allocator: *const std::ffi::c_void,
        keys: *const *const std::ffi::c_void,
        values: *const *const std::ffi::c_void,
        num_values: isize,
        key_callbacks: *const std::ffi::c_void,
        value_callbacks: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
    pub(super) fn CFRelease(cf: *const std::ffi::c_void);
    pub(super) static kCFBooleanTrue: *const std::ffi::c_void;
    static kCFTypeDictionaryKeyCallBacks: std::ffi::c_void;
    static kCFTypeDictionaryValueCallBacks: std::ffi::c_void;
}

#[cfg(target_os = "macos")]
pub fn is_accessibility_trusted() -> bool {
    // Pure, silent query: never prompts or triggers system modal permission popups.
    unsafe { AXIsProcessTrusted() }
}

#[cfg(not(target_os = "macos"))]
pub fn is_accessibility_trusted() -> bool {
    true
}

/// The process holding macOS Secure Event Input, when it is on.
///
/// While any process has `EnableSecureEventInput` active (a password field,
/// Terminal's "Secure Keyboard Entry", or an app that leaks it), WindowServer
/// stops delivering keyboard events to every event tap — ours included —
/// while mouse events keep flowing. The remote seat then moves the peer's
/// cursor but every keystroke lands in the Mac's frontmost app. There is no
/// way around it (that is the point of the feature); the caller names the
/// holder so the user can close or defocus it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecureInputHolder {
    /// 0 when the session dictionary does not name the owner.
    pub pid: i32,
    pub name: String,
}

#[cfg(target_os = "macos")]
#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

#[cfg(target_os = "macos")]
pub(super) fn is_secure_event_input_enabled() -> bool {
    unsafe { IsSecureEventInputEnabled() != 0 }
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *const std::ffi::c_void;
}

#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDictionaryGetValue(
        dict: *const std::ffi::c_void,
        key: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
    fn CFNumberGetValue(
        number: *const std::ffi::c_void,
        the_type: isize,
        value_ptr: *mut std::ffi::c_void,
    ) -> u8;
}

#[cfg(target_os = "macos")]
pub fn secure_input_holder() -> Option<SecureInputHolder> {
    // Cheap HIToolbox flag first; the session dictionary only when it is set.
    if unsafe { IsSecureEventInputEnabled() } == 0 {
        return None;
    }
    let pid = secure_input_pid().unwrap_or(0);
    let name = if pid > 0 {
        let mut buf = [0u8; 4096];
        let n = unsafe {
            libc::proc_pidpath(
                pid,
                buf.as_mut_ptr() as *mut std::ffi::c_void,
                buf.len() as u32,
            )
        };
        if n > 0 {
            app_label_from_path(&String::from_utf8_lossy(&buf[..n as usize]))
        } else {
            format!("pid {pid}")
        }
    } else {
        String::new()
    };
    Some(SecureInputHolder { pid, name })
}

/// `kCGSSessionSecureInputPID` from the current session dictionary.
#[cfg(target_os = "macos")]
pub(super) fn secure_input_pid() -> Option<i32> {
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT32_TYPE: isize = 3;
    unsafe {
        let dict = CGSessionCopyCurrentDictionary();
        if dict.is_null() {
            return None;
        }
        let key = CFStringCreateWithCString(
            std::ptr::null(),
            c"kCGSSessionSecureInputPID".as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let mut pid: i32 = 0;
        let found = !key.is_null() && {
            let v = CFDictionaryGetValue(dict, key);
            !v.is_null()
                && CFNumberGetValue(
                    v,
                    K_CF_NUMBER_SINT32_TYPE,
                    &mut pid as *mut i32 as *mut std::ffi::c_void,
                ) != 0
        };
        if !key.is_null() {
            CFRelease(key);
        }
        CFRelease(dict);
        (found && pid > 0).then_some(pid)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn secure_input_holder() -> Option<SecureInputHolder> {
    None
}

/// A human label for an executable path: the outermost `.app` bundle name
/// when there is one (`/Applications/ChatGPT.app/Contents/MacOS/ChatGPT` →
/// `ChatGPT`), else the file name.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn app_label_from_path(path: &str) -> String {
    path.split('/')
        .find_map(|seg| seg.strip_suffix(".app").filter(|s| !s.is_empty()))
        .or_else(|| path.rsplit('/').find(|s| !s.is_empty()))
        .unwrap_or(path)
        .to_string()
}

pub fn open_accessibility_settings() -> Result<(), CoreError> {
    #[cfg(target_os = "macos")]
    {
        unsafe {
            if let Ok(prompt_key_str) = std::ffi::CString::new("AXTrustedCheckOptionPrompt") {
                let prompt_key = CFStringCreateWithCString(
                    std::ptr::null(),
                    prompt_key_str.as_ptr(),
                    0x0800_0100, // kCFStringEncodingUTF8
                );
                if !prompt_key.is_null() {
                    let keys = [prompt_key];
                    let values = [kCFBooleanTrue];
                    let dict = CFDictionaryCreate(
                        std::ptr::null(),
                        keys.as_ptr(),
                        values.as_ptr(),
                        1,
                        &kCFTypeDictionaryKeyCallBacks as *const _ as *const _,
                        &kCFTypeDictionaryValueCallBacks as *const _ as *const _,
                    );
                    if !dict.is_null() {
                        let _ = AXIsProcessTrustedWithOptions(dict);
                        CFRelease(dict);
                    }
                    CFRelease(prompt_key);
                }
            }
        }
        std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn()
            .map_err(|e| CoreError::Json(format!("open settings: {e}")))?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Be honest instead of pretending success: Windows/Linux have no
        // macOS-style Accessibility prompt to open. The UI uses `ok` to
        // tell the user whether anything actually happened.
        Err(CoreError::Json(
            "accessibility settings are only applicable on macOS".to_string(),
        ))
    }
}

#[cfg(target_os = "macos")]
pub(super) struct MacTapContext {
    tx: InputHookSender,
    keyboard_armed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pressed_modifiers: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<u16>>>,
    tap_port: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    _retained_port: std::sync::Mutex<
        Option<objc2_core_foundation::CFRetained<objc2_core_foundation::CFMachPort>>,
    >,
}

/// Private WindowServer/Dock gesture-routing fields, reverse-engineered by
/// the Instant Space Switcher / Mac Mouse Fix / dockswipe projects (the
/// layout is undocumented but stable across recent macOS releases).
#[cfg(target_os = "macos")]
pub(super) mod dock_swipe {
    use crate::platform::InputHookSender;
    use objc2_core_foundation::CFMachPort;
    use objc2_core_graphics::{CGEvent, CGEventField};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    pub const K_CGS_EVENT_GESTURE: u32 = 29; // companion marker event
    pub const K_CGS_EVENT_DOCK_CONTROL: u32 = 30; // the actual dock-swipe event
    pub const K_MOTION_HORIZONTAL: i64 = 1;
    pub const K_MOTION_VERTICAL: i64 = 2;
    pub const PHASE_BEGAN: i64 = 1;
    pub const PHASE_CHANGED: i64 = 2;
    pub const PHASE_ENDED: i64 = 4;
    pub const PHASE_CANCELLED: i64 = 8;

    // CGEventField numbers (private).
    const F_SWIPE_MOTION: u32 = 123; // 1 horizontal, 2 vertical, 3 pinch
    const F_SWIPE_PROGRESS: u32 = 124; // cumulative distance, signed
    const F_GESTURE_PHASE: u32 = 132; // began/changed/ended/cancelled bits

    /// Minimum |progress| for a gesture to count as a deliberate swipe.
    /// Progress is a cumulative, screen-normalized distance; a full swipe
    /// reaches ~1.0. Calibrated against the per-event dumps if needed.
    pub const SWIPE_MIN_PROGRESS: f64 = 0.10;

    pub struct DockSwipeState {
        pub in_gesture: bool,
        pub max_abs_progress: f64,
        pub events: u64,
        pub dumped: u32,
        pub last_fire_ms: u128,
    }

    pub struct DockSwipeContext {
        pub armed: Arc<AtomicBool>,
        pub tx: InputHookSender,
        pub state: Mutex<DockSwipeState>,
        pub tap_port: AtomicUsize,
    }

    /// macOS 26 reports horizontal swipe progress with the opposite sign of
    /// earlier releases (iss: ISS_SWIPE_DIRECTION_REVERSED).
    fn os_major() -> u32 {
        static MAJOR: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *MAJOR.get_or_init(|| {
            // /System/Library/CoreServices/SystemVersion.plist carries
            // ProductVersion (e.g. "26.1") — dependency-free runtime read.
            let plist = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
                .unwrap_or_default();
            let mut major = 15u32;
            if let Some(pos) = plist.find("<key>ProductVersion</key>") {
                if let Some(rest) = plist.get(pos..) {
                    if let Some(start) = rest.find("<string>").map(|p| p + 8) {
                        if let Some(end) = rest[start..].find("</string>") {
                            let v = &rest[start..start + end];
                            if let Some(m) = v.split('.').next() {
                                if let Ok(n) = m.parse() {
                                    major = n;
                                }
                            }
                        }
                    }
                }
            }
            major
        })
    }

    pub unsafe extern "C-unwind" fn dock_swipe_callback(
        _proxy: objc2_core_graphics::CGEventTapProxy,
        event_type: objc2_core_graphics::CGEventType,
        event: core::ptr::NonNull<CGEvent>,
        user_info: *mut std::ffi::c_void,
    ) -> *mut CGEvent {
        let ctx = &*(user_info as *const DockSwipeContext);
        let cg_event = event.as_ref();

        // Tap-disabled self-heal (only while armed so local idle stays disabled).
        if event_type.0 == 0xFFFF_FFFE || event_type.0 == 0xFFFF_FFFF {
            if ctx.armed.load(Ordering::Acquire) {
                let port = ctx.tap_port.load(Ordering::SeqCst);
                if port != 0 {
                    let p = unsafe { &*(port as *const CFMachPort) };
                    CGEvent::tap_enable(p, true);
                }
            }
            return event.as_ptr();
        }

        // The type-29 marker accompanies every dock-swipe step; consume it
        // while armed so the system sees no partial gesture stream.
        if event_type.0 == K_CGS_EVENT_GESTURE {
            return if ctx.armed.load(Ordering::SeqCst) {
                std::ptr::null_mut()
            } else {
                event.as_ptr()
            };
        }
        if event_type.0 != K_CGS_EVENT_DOCK_CONTROL {
            return event.as_ptr();
        }

        let motion = CGEvent::integer_value_field(Some(cg_event), CGEventField(F_SWIPE_MOTION));
        if motion != K_MOTION_HORIZONTAL && motion != K_MOTION_VERTICAL {
            return event.as_ptr();
        }

        // When local, pass native macOS Spaces/Mission Control swipes straight
        // through without taking the mutex or emitting per-event logs.
        let armed = ctx.armed.load(Ordering::Acquire);
        if !armed {
            return event.as_ptr();
        }

        let phase = CGEvent::integer_value_field(Some(cg_event), CGEventField(F_GESTURE_PHASE));
        let progress = CGEvent::double_value_field(Some(cg_event), CGEventField(F_SWIPE_PROGRESS));

        let mut state = match ctx.state.lock() {
            Ok(s) => s,
            Err(_) => return event.as_ptr(),
        };
        if state.dumped < 12 {
            state.dumped += 1;
            tracing::info!(
                phase,
                progress = format!("{progress:.4}"),
                motion,
                armed,
                "dock-swipe event"
            );
        }
        // Field 132 is a BIT MASK (began=1, changed=2, ended=4, cancelled=8)
        // — combined values (e.g. 6 = changed|ended on the terminal event)
        // are legal. Test bits; exact equality misses real gestures.
        let began = phase & PHASE_BEGAN != 0;
        let changed = phase & PHASE_CHANGED != 0;
        let ended = phase & PHASE_ENDED != 0;
        let cancelled = phase & PHASE_CANCELLED != 0;
        if began {
            state.in_gesture = true;
            state.events = 1;
            state.max_abs_progress = progress.abs();
        } else if changed || (state.in_gesture && !ended && !cancelled) {
            if !state.in_gesture {
                state.in_gesture = true;
                state.events = 0;
                state.max_abs_progress = 0.0;
            }
            state.events += 1;
            if progress.abs() > state.max_abs_progress {
                state.max_abs_progress = progress.abs();
            }
        }
        if ended || cancelled {
            state.in_gesture = false;
            if progress.abs() > state.max_abs_progress {
                state.max_abs_progress = progress.abs();
            }
            // Finalize: fire the remote gesture when the swipe was deliberate.
            if armed
                && ended
                && !cancelled
                && state.events >= 2
                && state.max_abs_progress >= SWIPE_MIN_PROGRESS
            {
                // Vertical = Mission Control toggle. Direction-agnostic: the
                // remote side gets Win+Tab, which is itself a toggle (swipe
                // again to dismiss) — and the macOS>=26 progress-sign flip
                // is unobservable in that semantics.
                if motion == K_MOTION_VERTICAL {
                    let now_ms = super::now_mono_ms() as u128;
                    if now_ms.saturating_sub(state.last_fire_ms) >= 400 {
                        state.last_fire_ms = now_ms;
                        tracing::info!(
                            progress = format!("{progress:.4}"),
                            "dock swipe (vertical) suppressed locally; forwarding remote task view toggle"
                        );
                        let _ = ctx
                            .tx
                            .send(crate::platform::RawInput::GestureSwipe { direction: 0 });
                    }
                } else {
                    let mut direction: i8 = if progress < 0.0 { -1 } else { 1 };
                    if os_major() >= 26 {
                        direction = -direction;
                    }
                    let now_ms = super::now_mono_ms() as u128;
                    if now_ms.saturating_sub(state.last_fire_ms) >= 400 {
                        state.last_fire_ms = now_ms;
                        tracing::info!(
                            progress = format!("{progress:.4}"),
                            direction,
                            "dock swipe suppressed locally; forwarding remote app switch"
                        );
                        let _ = ctx
                            .tx
                            .send(crate::platform::RawInput::GestureSwipe { direction });
                    }
                }
            }
            *state = DockSwipeState {
                in_gesture: false,
                max_abs_progress: 0.0,
                events: 0,
                dumped: state.dumped,
                last_fire_ms: state.last_fire_ms,
            };
        }

        if armed {
            // Consumed: the Dock never sees the swipe, so macOS does not
            // switch the local Space. The app switch happens on the remote.
            std::ptr::null_mut()
        } else {
            event.as_ptr()
        }
    }
}

/// Install the session-level dock-swipe event tap. Runs on its own thread
/// with its own CFRunLoop (same pattern as the HID input tap).
#[cfg(target_os = "macos")]
pub fn start_dock_swipe_tap(
    armed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    dock_tap_port: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    tx: InputHookSender,
) -> Result<(), CoreError> {
    use objc2_core_foundation::{kCFRunLoopCommonModes, CFMachPort, CFRunLoop};
    use objc2_core_graphics::{
        CGEvent, CGEventMask, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    if !is_accessibility_trusted() {
        return Err(CoreError::Json(
            "macOS Accessibility permission is required for gesture capture".into(),
        ));
    }

    let mask: CGEventMask = (1u64 << dock_swipe::K_CGS_EVENT_GESTURE)
        | (1u64 << dock_swipe::K_CGS_EVENT_DOCK_CONTROL)
        | (1u64 << 62)
        | (1u64 << 63);

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();

    let builder = std::thread::Builder::new().name("dock-swipe-tap".into());
    builder
        .spawn(move || unsafe {
            let _ = promote_current_thread_realtime_input();
            let ctx = Box::new(dock_swipe::DockSwipeContext {
                armed,
                tx,
                state: Mutex::new(dock_swipe::DockSwipeState {
                    in_gesture: false,
                    max_abs_progress: 0.0,
                    events: 0,
                    dumped: 0,
                    last_fire_ms: 0,
                }),
                tap_port: AtomicUsize::new(0),
            });
            let user_info_ptr =
                &*ctx as *const dock_swipe::DockSwipeContext as *mut std::ffi::c_void;
            // The context must outlive this function; the runloop below never
            // returns, so leaking is unnecessary — but the callback holds the
            // raw pointer, so keep the Box alive by forgetting it. The tap is
            // torn down only at process exit.
            std::mem::forget(ctx);

            let tap = CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                mask,
                Some(dock_swipe::dock_swipe_callback),
                user_info_ptr,
            );
            let port = match tap {
                Some(p) => p,
                None => {
                    let _ = ready_tx.send(Err(
                        "CGEventTapCreate(session) returned null (Accessibility required)".into(),
                    ));
                    return;
                }
            };
            let rl_source = match CFMachPort::new_run_loop_source(None, Some(&port), 0) {
                Some(s) => s,
                None => {
                    let _ = ready_tx.send(Err("CFMachPortCreateRunLoopSource failed".into()));
                    return;
                }
            };
            if let Some(rl) = CFRunLoop::current() {
                rl.add_source(Some(&rl_source), kCFRunLoopCommonModes);
                let port_addr = &*port as *const CFMachPort as usize;
                // The context was leaked (still valid): update its tap port
                // through the same pointer the callback uses.
                let ctx_ref = &*(user_info_ptr as *const dock_swipe::DockSwipeContext);
                ctx_ref.tap_port.store(port_addr, Ordering::SeqCst);
                dock_tap_port.store(port_addr, Ordering::SeqCst);
                CGEvent::tap_enable(&port, ctx_ref.armed.load(Ordering::SeqCst));
                let _ = ready_tx.send(Ok(()));
                CFRunLoop::run();
                super::hooks_win::clear_mac_tap_slot(&dock_tap_port);
                super::hooks_win::clear_mac_tap_slot(&ctx_ref.tap_port);
            } else {
                let _ = ready_tx.send(Err("CFRunLoopGetCurrent returned null".into()));
            }
        })
        .map_err(|e| CoreError::Json(format!("spawn dock-swipe tap thread: {e}")))?;

    ready_rx
        .recv()
        .map_err(|e| CoreError::Json(format!("dock-swipe tap ready channel: {e}")))?
        .map_err(CoreError::Json)?;
    tracing::info!(
        "dock-swipe tap armed (four-finger swipe → remote app switch while controlling)"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
static MAC_MOD_BITS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_os = "macos")]
static SWALLOWED_LOCAL_HOTKEY_MAC_KEYS: [std::sync::atomic::AtomicBool; 256] =
    [const { std::sync::atomic::AtomicBool::new(false) }; 256];

#[cfg(target_os = "macos")]
static SWALLOWED_MAC_BUTTONS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_os = "macos")]
pub fn is_crossing_modifier_held(modifier: crate::store::CrossingModifier) -> bool {
    use crate::store::CrossingModifier;
    use std::sync::atomic::Ordering;
    let bits = MAC_MOD_BITS.load(Ordering::Acquire);
    match modifier {
        CrossingModifier::None => true,
        CrossingModifier::Ctrl => (bits & super::hotkeys::MOD_BIT_CTRL) != 0,
        CrossingModifier::Alt => (bits & super::hotkeys::MOD_BIT_ALT) != 0,
        CrossingModifier::Shift => (bits & super::hotkeys::MOD_BIT_SHIFT) != 0,
    }
}

#[cfg(target_os = "macos")]
pub fn start_input_hooks(tx: InputHookSender) -> Result<HookControl, CoreError> {
    use objc2_core_foundation::{kCFRunLoopCommonModes, CFMachPort, CFRunLoop};
    use objc2_core_graphics::{
        CGEvent, CGEventField, CGEventFlags, CGEventMask, CGEventTapLocation, CGEventTapOptions,
        CGEventTapPlacement, CGEventTapProxy, CGEventType,
    };
    use std::sync::atomic::Ordering;

    // §175: process-level single-start guard, twin of the Windows SENDER
    // OnceLock. A second spawn would create a SECOND CGEventTap plus a
    // second consumer thread; the runtime only holds the first
    // HookControl, so the orphan tap would keep swallowing/passing events
    // from a `keyboard_armed` Arc nobody can disarm. Hooks live for the
    // whole process (see dock-swipe note) — a re-arm goes through
    // `HookControl::set_keyboard`, never a re-spawn.
    static HOOKS_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if HOOKS_STARTED
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_err()
    {
        return Err(CoreError::Json("input hooks already started".into()));
    }

    if !is_accessibility_trusted() {
        // Release the §175 claim: the watcher retries every tick and must
        // be able to start once the user grants Accessibility.
        HOOKS_STARTED.store(false, std::sync::atomic::Ordering::SeqCst);
        return Err(CoreError::Json(
            "macOS Accessibility permission is required for global input capture (System Settings > Privacy & Security > Accessibility)".into(),
        ));
    }

    let keyboard_armed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tap_port = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dock_tap_port = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pressed_modifiers =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let tx_swipe = tx.clone();

    let control = HookControl {
        keyboard_armed: std::sync::Arc::clone(&keyboard_armed),
        tap_port: std::sync::Arc::clone(&tap_port),
        dock_tap_port: std::sync::Arc::clone(&dock_tap_port),
        pressed_modifiers: std::sync::Arc::clone(&pressed_modifiers),
        tx: tx.clone(),
    };
    let keyboard_armed_thread = std::sync::Arc::clone(&keyboard_armed);
    let tap_port_thread = std::sync::Arc::clone(&tap_port);
    let pressed_modifiers_thread = std::sync::Arc::clone(&pressed_modifiers);

    unsafe extern "C-unwind" fn tap_callback(
        _proxy: CGEventTapProxy,
        event_type: CGEventType,
        event: std::ptr::NonNull<CGEvent>,
        user_info: *mut std::ffi::c_void,
    ) -> *mut CGEvent {
        let ctx = &*(user_info as *const MacTapContext);
        let cg_event = event.as_ref();

        if event_type == CGEventType::TapDisabledByTimeout
            || event_type == CGEventType::TapDisabledByUserInput
        {
            let port_addr = ctx.tap_port.load(Ordering::SeqCst);
            if port_addr != 0 {
                let port = unsafe { &*(port_addr as *const CFMachPort) };
                CGEvent::tap_enable(port, true);
            }
            // §231: a disabled tap is input lag the user feels (macOS
            // drops the tap when the callback misses its deadline under CPU
            // load). Count it and say so, at most once per 5 s.
            let n = TAP_REENABLE_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
            let now = now_mono_ms();
            let last = TAP_REENABLE_WARNED_AT_MS.load(Ordering::Relaxed);
            if due_after(now, last, 5_000) {
                TAP_REENABLE_WARNED_AT_MS.store(now, Ordering::Relaxed);
                let by_timeout = event_type == CGEventType::TapDisabledByTimeout;
                tracing::warn!(count = n, by_timeout, "event tap was disabled; re-enabled");
            }
            return event.as_ptr();
        }

        let user_data =
            CGEvent::integer_value_field(Some(cg_event), CGEventField::EventSourceUserData);
        if user_data == TETHERLY_INJECTED_MAGIC {
            if matches!(
                event_type,
                CGEventType::MouseMoved
                    | CGEventType::LeftMouseDragged
                    | CGEventType::RightMouseDragged
                    | CGEventType::OtherMouseDragged
            ) {
                let loc = CGEvent::location(Some(cg_event));
                super::keymap_display::bump_cursor_baseline_epoch();
                hook_move_state::anchor(loc.x.floor() as i32, loc.y.floor() as i32);
            }
            return event.as_ptr();
        }

        // v0.2.34: any physical button-down or scroll reveals the idle hide applied
        // when the controller left this screen (move/drag reveals after warp-echo filtering).
        if matches!(
            event_type,
            CGEventType::LeftMouseDown
                | CGEventType::RightMouseDown
                | CGEventType::OtherMouseDown
                | CGEventType::ScrollWheel
        ) {
            reveal_idle_hidden_cursor();
        }

        match event_type {
            CGEventType::MouseMoved
            | CGEventType::LeftMouseDragged
            | CGEventType::RightMouseDragged
            | CGEventType::OtherMouseDragged => {
                let loc = CGEvent::location(Some(cg_event));
                let (x, y) = (loc.x.floor() as i32, loc.y.floor() as i32);
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                if hook_move_state::take_warp_echo_reset_baseline(x, y) {
                    // Echo of our own programmatic warp: swallow it without
                    // feeding the roaming engine, and anchor the position
                    // baseline at the warp target.
                    return if armed {
                        std::ptr::null_mut()
                    } else {
                        event.as_ptr()
                    };
                }
                reveal_idle_hidden_cursor();
                // §231: deltas from consecutive POSITIONS (Windows parity).
                // CGEvent HID deltas span a warp teleport, which forced the
                // old echo-count/settle-zeroing scheme that ate real motion
                // after every per-batch recenter. HID deltas only stand in
                // on an axis clamped at the screen boundary (edge push).
                let (pdx, pdy) = hook_move_state::consume_silent_warp_delta(x, y)
                    .unwrap_or_else(|| hook_move_state::advance(x, y, None));
                let hdx =
                    CGEvent::integer_value_field(Some(cg_event), CGEventField::MouseEventDeltaX)
                        as i32;
                let hdy =
                    CGEvent::integer_value_field(Some(cg_event), CGEventField::MouseEventDeltaY)
                        as i32;
                let (vx, vy, vw, vh) = super::keymap_display::cached_virtual_desktop_bounds();
                let (screen_w, screen_h) = cached_screen_size();
                let mut dx = clamped_axis_delta(x - vx, pdx, hdx, vw);
                let mut dy = clamped_axis_delta(y - vy, pdy, hdy, vh);
                // v0.2.26: Deskflow bogus-motion filter. A pre-warp event
                // consumed after the anchor spans the teleport (hundreds of
                // px); a real hand cannot cover center-to-edge in one event.
                if hook_delta_is_bogus(dx, dy, screen_w, screen_h) {
                    dx = 0;
                    dy = 0;
                }
                // While captured a zero-delta Move carries nothing for the
                // engine and would only trigger another recenter warp.
                if !armed || (dx, dy) != (0, 0) {
                    let _ = ctx.tx.send(RawInput::Move { x, y, dx, dy });
                }
                if armed {
                    std::ptr::null_mut()
                } else {
                    event.as_ptr()
                }
            }
            CGEventType::LeftMouseDown => {
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                if tap_reports_button(tetherly_core::BTN_LEFT, armed) {
                    let _ = ctx.tx.send(RawInput::Button {
                        mask: tetherly_core::BTN_LEFT,
                        down: true,
                    });
                }
                if armed {
                    SWALLOWED_MAC_BUTTONS.fetch_or(tetherly_core::BTN_LEFT, Ordering::SeqCst);
                    std::ptr::null_mut()
                } else {
                    event.as_ptr()
                }
            }
            CGEventType::LeftMouseUp => {
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                let was_swallowed = (SWALLOWED_MAC_BUTTONS
                    .fetch_and(!tetherly_core::BTN_LEFT, Ordering::SeqCst)
                    & tetherly_core::BTN_LEFT)
                    != 0;
                if was_swallowed {
                    let _ = ctx.tx.send(RawInput::Button {
                        mask: tetherly_core::BTN_LEFT,
                        down: false,
                    });
                    std::ptr::null_mut()
                } else {
                    if tap_reports_button(tetherly_core::BTN_LEFT, armed) {
                        let _ = ctx.tx.send(RawInput::Button {
                            mask: tetherly_core::BTN_LEFT,
                            down: false,
                        });
                    }
                    event.as_ptr()
                }
            }
            CGEventType::RightMouseDown => {
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                if armed {
                    SWALLOWED_MAC_BUTTONS.fetch_or(tetherly_core::BTN_RIGHT, Ordering::SeqCst);
                    let _ = ctx.tx.send(RawInput::Button {
                        mask: tetherly_core::BTN_RIGHT,
                        down: true,
                    });
                    std::ptr::null_mut()
                } else {
                    event.as_ptr()
                }
            }
            CGEventType::RightMouseUp => {
                let was_swallowed = (SWALLOWED_MAC_BUTTONS
                    .fetch_and(!tetherly_core::BTN_RIGHT, Ordering::SeqCst)
                    & tetherly_core::BTN_RIGHT)
                    != 0;
                if was_swallowed {
                    let _ = ctx.tx.send(RawInput::Button {
                        mask: tetherly_core::BTN_RIGHT,
                        down: false,
                    });
                    std::ptr::null_mut()
                } else {
                    event.as_ptr()
                }
            }
            CGEventType::OtherMouseDown => {
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                if armed {
                    let btn_num = CGEvent::integer_value_field(
                        Some(cg_event),
                        CGEventField::MouseEventButtonNumber,
                    );
                    if let Some(mask) = mac_other_mouse_button_mask(btn_num) {
                        SWALLOWED_MAC_BUTTONS.fetch_or(mask, Ordering::SeqCst);
                        let _ = ctx.tx.send(RawInput::Button { mask, down: true });
                        return std::ptr::null_mut();
                    }
                }
                event.as_ptr()
            }
            CGEventType::OtherMouseUp => {
                let btn_num = CGEvent::integer_value_field(
                    Some(cg_event),
                    CGEventField::MouseEventButtonNumber,
                );
                if let Some(mask) = mac_other_mouse_button_mask(btn_num) {
                    let was_swallowed =
                        (SWALLOWED_MAC_BUTTONS.fetch_and(!mask, Ordering::SeqCst) & mask) != 0;
                    if was_swallowed {
                        let _ = ctx.tx.send(RawInput::Button { mask, down: false });
                        return std::ptr::null_mut();
                    }
                }
                event.as_ptr()
            }
            CGEventType::ScrollWheel => {
                thread_local! {
                    static MAC_SCROLL_REM_X: std::cell::RefCell<i32> = const { std::cell::RefCell::new(0) };
                    static MAC_SCROLL_REM_Y: std::cell::RefCell<i32> = const { std::cell::RefCell::new(0) };
                }
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                if armed {
                    let mut dy = CGEvent::integer_value_field(
                        Some(cg_event),
                        CGEventField::ScrollWheelEventDeltaAxis1,
                    ) as i16;
                    let mut dx = CGEvent::integer_value_field(
                        Some(cg_event),
                        CGEventField::ScrollWheelEventDeltaAxis2,
                    ) as i16;
                    if dy == 0 {
                        let pty = CGEvent::integer_value_field(
                            Some(cg_event),
                            CGEventField::ScrollWheelEventPointDeltaAxis1,
                        ) as i16;
                        if pty != 0 {
                            dy = MAC_SCROLL_REM_Y
                                .with(|r| mac_scroll_accumulate(&mut r.borrow_mut(), pty));
                        }
                    } else {
                        MAC_SCROLL_REM_Y.with(|r| *r.borrow_mut() = 0);
                    }
                    if dx == 0 {
                        let ptx = CGEvent::integer_value_field(
                            Some(cg_event),
                            CGEventField::ScrollWheelEventPointDeltaAxis2,
                        ) as i16;
                        if ptx != 0 {
                            dx = MAC_SCROLL_REM_X
                                .with(|r| mac_scroll_accumulate(&mut r.borrow_mut(), ptx));
                        }
                    } else {
                        MAC_SCROLL_REM_X.with(|r| *r.borrow_mut() = 0);
                    }
                    dx = dx.saturating_neg();
                    if dy != 0 || dx != 0 {
                        let _ = ctx.tx.send(RawInput::Wheel { dx, dy });
                    }
                    std::ptr::null_mut()
                } else {
                    MAC_SCROLL_REM_X.with(|r| *r.borrow_mut() = 0);
                    MAC_SCROLL_REM_Y.with(|r| *r.borrow_mut() = 0);
                    event.as_ptr()
                }
            }
            CGEventType::KeyDown => {
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                let keycode = CGEvent::integer_value_field(
                    Some(cg_event),
                    CGEventField::KeyboardEventKeycode,
                ) as u16;
                let flags = CGEvent::flags(Some(cg_event));
                let is_repeat = CGEvent::integer_value_field(
                    Some(cg_event),
                    CGEventField::KeyboardEventAutorepeat,
                ) != 0;

                let mut mod_bits = 0u8;
                if flags.contains(CGEventFlags::MaskControl) {
                    mod_bits |= super::hotkeys::MOD_BIT_CTRL;
                }
                if flags.contains(CGEventFlags::MaskAlternate) {
                    mod_bits |= super::hotkeys::MOD_BIT_ALT;
                }
                if flags.contains(CGEventFlags::MaskShift) {
                    mod_bits |= super::hotkeys::MOD_BIT_SHIFT;
                }
                if flags.contains(CGEventFlags::MaskCommand) {
                    mod_bits |= super::hotkeys::MOD_BIT_META;
                }
                MAC_MOD_BITS.store(mod_bits, Ordering::Release);

                // 1) Customizable global hotkeys matched in BOTH Local and Remote seats.
                if !is_repeat {
                    if let Some(vk) = mac_keycode_to_win_vk(keycode) {
                        if let Some(action_id) = super::hotkeys::match_hotkey_lockfree(mod_bits, vk)
                        {
                            if action_id == super::hotkeys::HOTKEY_ID_EMERGENCY_RECLAIM {
                                if armed {
                                    if (vk as usize) < SWALLOWED_MAC_KEYS.len() {
                                        SWALLOWED_MAC_KEYS[vk as usize]
                                            .store(true, Ordering::SeqCst);
                                    }
                                    let _ = ctx.tx.send(RawInput::EmergencyEscape);
                                    if let Ok(mut pressed) = ctx.pressed_modifiers.lock() {
                                        for mac_key in pressed.drain() {
                                            if let Some(m_vk) = mac_keycode_to_win_vk(mac_key) {
                                                let _ = ctx.tx.send(RawInput::Key {
                                                    code: m_vk,
                                                    down: false,
                                                });
                                            }
                                        }
                                    }
                                    drain_swallowed_mac_keys(&ctx.tx);
                                    return std::ptr::null_mut();
                                }
                            } else {
                                if armed {
                                    if (vk as usize) < SWALLOWED_MAC_KEYS.len() {
                                        SWALLOWED_MAC_KEYS[vk as usize]
                                            .store(true, Ordering::SeqCst);
                                    }
                                } else if (vk as usize) < SWALLOWED_LOCAL_HOTKEY_MAC_KEYS.len() {
                                    SWALLOWED_LOCAL_HOTKEY_MAC_KEYS[vk as usize]
                                        .store(true, Ordering::SeqCst);
                                }
                                let _ = ctx.tx.send(RawInput::Hotkey { action_id });
                                return std::ptr::null_mut();
                            }
                        }
                    }
                }

                // 2) Unconditional failsafe when armed: triple-tap Esc (<400ms) or Ctrl+Cmd+Esc.
                if armed && keycode == 0x35 && !is_repeat {
                    static LAST_ESC_MS: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    static ESC_TAP_COUNT: std::sync::atomic::AtomicU32 =
                        std::sync::atomic::AtomicU32::new(0);
                    let now_ms = now_mono_ms();
                    let prev_esc = LAST_ESC_MS.swap(now_ms, Ordering::SeqCst);
                    let has_ctrl = flags.contains(CGEventFlags::MaskControl);
                    let has_alt = flags.contains(CGEventFlags::MaskAlternate);
                    let has_cmd = flags.contains(CGEventFlags::MaskCommand);

                    let is_cmd_esc = has_ctrl && has_cmd && !has_alt;
                    let tap_interval = now_ms.saturating_sub(prev_esc);
                    let is_triple_tap = if tap_interval < 400 {
                        ESC_TAP_COUNT.fetch_add(1, Ordering::SeqCst) + 1 >= 3
                    } else {
                        ESC_TAP_COUNT.store(1, Ordering::SeqCst);
                        false
                    };

                    if is_cmd_esc || is_triple_tap {
                        ESC_TAP_COUNT.store(0, Ordering::SeqCst);
                        let _ = ctx.tx.send(RawInput::EmergencyEscape);
                        if let Ok(mut pressed) = ctx.pressed_modifiers.lock() {
                            for mac_key in pressed.drain() {
                                if let Some(vk) = mac_keycode_to_win_vk(mac_key) {
                                    let _ = ctx.tx.send(RawInput::Key {
                                        code: vk,
                                        down: false,
                                    });
                                }
                            }
                        }
                        drain_swallowed_mac_keys(&ctx.tx);
                        return std::ptr::null_mut();
                    }
                }

                if armed {
                    match armed_key_decision(keycode) {
                        ArmedKeyDecision::Forward { vk } => {
                            if (vk as usize) < SWALLOWED_MAC_KEYS.len() {
                                SWALLOWED_MAC_KEYS[vk as usize].store(true, Ordering::SeqCst);
                            }
                            let _ = ctx.tx.send(RawInput::Key {
                                code: vk,
                                down: true,
                            });
                            std::ptr::null_mut()
                        }
                        ArmedKeyDecision::PassThrough => event.as_ptr(),
                    }
                } else {
                    event.as_ptr()
                }
            }
            CGEventType::KeyUp => {
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                let keycode = CGEvent::integer_value_field(
                    Some(cg_event),
                    CGEventField::KeyboardEventKeycode,
                ) as u16;
                if let ArmedKeyDecision::Forward { vk } = armed_key_decision(keycode) {
                    if !armed
                        && (vk as usize) < SWALLOWED_LOCAL_HOTKEY_MAC_KEYS.len()
                        && SWALLOWED_LOCAL_HOTKEY_MAC_KEYS[vk as usize]
                            .swap(false, Ordering::SeqCst)
                    {
                        return std::ptr::null_mut();
                    }
                    let was_swallowed = (vk as usize) < SWALLOWED_MAC_KEYS.len()
                        && SWALLOWED_MAC_KEYS[vk as usize].swap(false, Ordering::SeqCst);
                    if armed || was_swallowed {
                        let _ = ctx.tx.send(RawInput::Key {
                            code: vk,
                            down: false,
                        });
                        return std::ptr::null_mut();
                    }
                }
                event.as_ptr()
            }
            CGEventType::FlagsChanged => {
                let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                let keycode = CGEvent::integer_value_field(
                    Some(cg_event),
                    CGEventField::KeyboardEventKeycode,
                ) as u16;

                if keycode == 0x39 {
                    // Caps Lock on macOS only generates FlagsChanged toggle state transitions without
                    // individual hardware KeyUp events. On Windows, Caps Lock requires a full press
                    // cycle (KeyDown + KeyUp) to toggle the VK_CAPITAL latch state cleanly without
                    // leaving VK_CAPITAL permanently held down.
                    if armed {
                        let _ = ctx.tx.send(RawInput::Key {
                            code: 0x14, // VK_CAPITAL
                            down: true,
                        });
                        let _ = ctx.tx.send(RawInput::Key {
                            code: 0x14, // VK_CAPITAL
                            down: false,
                        });
                        return std::ptr::null_mut();
                    } else {
                        return event.as_ptr();
                    }
                }

                let flags = CGEvent::flags(Some(cg_event));
                let mut mod_bits = 0u8;
                if flags.contains(CGEventFlags::MaskControl) {
                    mod_bits |= super::hotkeys::MOD_BIT_CTRL;
                }
                if flags.contains(CGEventFlags::MaskAlternate) {
                    mod_bits |= super::hotkeys::MOD_BIT_ALT;
                }
                if flags.contains(CGEventFlags::MaskShift) {
                    mod_bits |= super::hotkeys::MOD_BIT_SHIFT;
                }
                if flags.contains(CGEventFlags::MaskCommand) {
                    mod_bits |= super::hotkeys::MOD_BIT_META;
                }
                MAC_MOD_BITS.store(mod_bits, Ordering::Release);

                let mask = match keycode {
                    0x37 | 0x36 => CGEventFlags::MaskCommand,
                    0x38 | 0x3C => CGEventFlags::MaskShift,
                    0x3A | 0x3D => CGEventFlags::MaskAlternate,
                    0x3B | 0x3E => CGEventFlags::MaskControl,
                    0x3F => CGEventFlags::MaskSecondaryFn,
                    _ => CGEventFlags::empty(),
                };

                if mask.is_empty() {
                    return event.as_ptr();
                }

                let is_down = if let Ok(mut pressed) = ctx.pressed_modifiers.lock() {
                    mac_modifier_is_down(flags.bits(), keycode, flags.contains(mask), &mut pressed)
                } else {
                    flags.contains(mask)
                };

                if armed {
                    match armed_key_decision(keycode) {
                        ArmedKeyDecision::Forward { vk } => {
                            let _ = ctx.tx.send(RawInput::Key {
                                code: vk,
                                down: is_down,
                            });
                            std::ptr::null_mut()
                        }
                        // Same unmapped-key rule as KeyDown/KeyUp: Fn flags
                        // transitions must not be swallowed locally, or the
                        // OS keeps the Fn latch asserted.
                        ArmedKeyDecision::PassThrough => event.as_ptr(),
                    }
                } else {
                    event.as_ptr()
                }
            }
            _ => {
                const NX_SYSDEFINED: u32 = 14;
                if event_type.0 == NX_SYSDEFINED {
                    let armed = ctx.keyboard_armed.load(Ordering::SeqCst);
                    if armed {
                        let mut swallowed = false;
                        objc2::rc::autoreleasepool(|_| {
                            if let Some(ns_event) =
                                objc2_app_kit::NSEvent::eventWithCGEvent(cg_event)
                            {
                                if ns_event.subtype().0 == 8 {
                                    swallowed = true;
                                    let data1 = ns_event.data1() as i64;
                                    let nx_key_id = ((data1 & 0xFFFF_0000) >> 16) as u32;
                                    let is_down = (data1 & 0x100) == 0;
                                    let win_vk = match nx_key_id {
                                        0 => Some(0xAF),       // NX_KEYTYPE_SOUND_UP -> VK_VOLUME_UP
                                        1 => Some(0xAE), // NX_KEYTYPE_SOUND_DOWN -> VK_VOLUME_DOWN
                                        7 => Some(0xAD), // NX_KEYTYPE_MUTE -> VK_VOLUME_MUTE
                                        16 => Some(0xB3), // NX_KEYTYPE_PLAY -> VK_MEDIA_PLAY_PAUSE
                                        17 | 19 => Some(0xB0), // NX_KEYTYPE_NEXT / FAST -> VK_MEDIA_NEXT_TRACK
                                        18 | 20 => Some(0xB1), // NX_KEYTYPE_PREVIOUS / REWIND -> VK_MEDIA_PREV_TRACK
                                        5 => Some(0x2F),       // NX_KEYTYPE_HELP -> VK_HELP
                                        13 => Some(0x5B),      // NX_KEYTYPE_LAUNCH_PANEL -> VK_LWIN
                                        _ => None,
                                    };
                                    if let Some(vk) = win_vk {
                                        if matches!(vk, 0xAD..=0xB3) {
                                            // Media pulse keys (Volume, Mute, Play/Pause, Next/Prev):
                                            // Send a full down+up pulse for each tap or repeat event,
                                            // preventing stuck media keys and enabling smooth volume repeat.
                                            if is_down {
                                                let _ = ctx.tx.send(RawInput::Key {
                                                    code: vk,
                                                    down: true,
                                                });
                                                let _ = ctx.tx.send(RawInput::Key {
                                                    code: vk,
                                                    down: false,
                                                });
                                            }
                                        } else {
                                            let _ = ctx.tx.send(RawInput::Key {
                                                code: vk,
                                                down: is_down,
                                            });
                                        }
                                    }
                                }
                            }
                        });
                        if swallowed {
                            return std::ptr::null_mut();
                        }
                    }
                }
                event.as_ptr()
            }
        }
    }

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

    if let Err(e) = std::thread::Builder::new()
        .name("tetherly-input-tap".into())
        .spawn(move || {
            // §218 + real-time lift: Mach time-constraint policy puts the tap
            // callback at priority 97R so high CPU cannot starve HID delivery.
            let qos_lifted = promote_current_thread_realtime_input();
            if !qos_lifted {
                tracing::debug!(
                    "input tap thread: realtime/QoS lift declined; running at inherited class"
                );
            }
            let _ = screen_size();
            let ctx = Box::new(MacTapContext {
                tx,
                keyboard_armed: keyboard_armed_thread,
                pressed_modifiers: pressed_modifiers_thread,
                tap_port: tap_port_thread,
                _retained_port: std::sync::Mutex::new(None),
            });

            let mask: CGEventMask = (1u64 << CGEventType::MouseMoved.0)
                | (1u64 << CGEventType::LeftMouseDown.0)
                | (1u64 << CGEventType::LeftMouseUp.0)
                | (1u64 << CGEventType::LeftMouseDragged.0)
                | (1u64 << CGEventType::RightMouseDown.0)
                | (1u64 << CGEventType::RightMouseUp.0)
                | (1u64 << CGEventType::RightMouseDragged.0)
                | (1u64 << CGEventType::OtherMouseDown.0)
                | (1u64 << CGEventType::OtherMouseUp.0)
                | (1u64 << CGEventType::OtherMouseDragged.0)
                | (1u64 << CGEventType::ScrollWheel.0)
                | (1u64 << CGEventType::KeyDown.0)
                | (1u64 << CGEventType::KeyUp.0)
                | (1u64 << CGEventType::FlagsChanged.0)
                | (1u64 << 14) // NX_SYSDEFINED = 14 (media keys, volume up/down/mute, etc.)
                // kCGEventTapDisabledByTimeout (0xFFFFFFFE) and
                // kCGEventTapDisabledByUserInput (0xFFFFFFFF) land on mask
                // bits 62/63 on 64-bit (CGEventMaskBit wraps the shift).
                // Without them the tap never receives the disabled
                // notification and the self-healing re-enable in
                // `tap_callback` stays unreachable.
                | (1u64 << 62)
                | (1u64 << 63);

            let user_info_ptr = &*ctx as *const MacTapContext as *mut std::ffi::c_void;

            let tap = unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::HIDEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(tap_callback),
                    user_info_ptr,
                )
            };

            let port = match tap {
                Some(p) => p,
                None => {
                    let _ = ready_tx.send(Err(
                        "CGEventTapCreate returned null (Accessibility permission required)".into(),
                    ));
                    return;
                }
            };

            let rl_source = match CFMachPort::new_run_loop_source(None, Some(&port), 0) {
                Some(s) => s,
                None => {
                    let _ = ready_tx.send(Err("CFMachPortCreateRunLoopSource failed".into()));
                    return;
                }
            };

            if let Some(rl) = CFRunLoop::current() {
                rl.add_source(Some(&rl_source), unsafe { kCFRunLoopCommonModes });
                CGEvent::tap_enable(&port, true);
                ctx.tap_port
                    .store(&*port as *const CFMachPort as usize, Ordering::SeqCst);
                if let Ok(mut guard) = ctx._retained_port.lock() {
                    *guard = Some(port);
                }
                let _ = ready_tx.send(Ok(()));
                CFRunLoop::run();
                super::hooks_win::clear_mac_tap_slot(&ctx.tap_port);
                if let Ok(mut guard) = ctx._retained_port.lock() {
                    *guard = None;
                }
            } else {
                let _ = ready_tx.send(Err("CFRunLoopGetCurrent returned null".into()));
            }
        })
    {
        HOOKS_STARTED.store(false, Ordering::SeqCst);
        return Err(CoreError::Json(format!("spawn input tap thread: {e}")));
    }

    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(msg)) => {
            HOOKS_STARTED.store(false, Ordering::SeqCst);
            return Err(CoreError::Json(msg));
        }
        Err(e) => {
            HOOKS_STARTED.store(false, Ordering::SeqCst);
            return Err(CoreError::Json(format!("input hook ready channel: {e}")));
        }
    }

    // Dock-swipe tap (session level): intercepts the private type-30
    // kIOHIDEventTypeDockSwipe stream BEFORE the Dock sees it. Spawned only
    // after the primary tap succeeds so a failed Accessibility/tap start does
    // not leave an orphan session tap.
    {
        let armed = std::sync::Arc::clone(&keyboard_armed);
        let dock_port = std::sync::Arc::clone(&dock_tap_port);
        std::thread::Builder::new()
            .name("dock-swipe-tap".into())
            .spawn(move || {
                if let Err(e) = start_dock_swipe_tap(armed, dock_port, tx_swipe) {
                    tracing::warn!("dock-swipe tap unavailable: {e}");
                }
            })
            .ok();
    }

    Ok(control)
}

/// Pure continuous-scroll point accumulator for smooth macOS trackpads
/// (~12 pt per discrete wheel detent instead of `signum()`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn mac_scroll_accumulate(rem: &mut i32, pts: i16) -> i16 {
    const PTS_PER_DETENT: i32 = 12;
    *rem += pts as i32;
    let detents = *rem / PTS_PER_DETENT;
    *rem -= detents * PTS_PER_DETENT;
    detents.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// Resolve modifier down/up from hardware device-dependent `CGEventFlags`
/// bits when present (0x0001..=0x2000), falling back to aggregate mask toggle
/// only if device bits are absent. Prevents state inversion across armed boundaries.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn mac_modifier_is_down(
    flags_bits: u64,
    keycode: u16,
    agg_down: bool,
    pressed: &mut std::collections::HashSet<u16>,
) -> bool {
    const DEVICE_MOD_MASK: u64 = 0x207F;
    let dev_bit: u64 = match keycode {
        0x3B => 0x0001, // Left Ctrl
        0x3E => 0x2000, // Right Ctrl
        0x38 => 0x0002, // Left Shift
        0x3C => 0x0004, // Right Shift
        0x37 => 0x0008, // Left Cmd
        0x36 => 0x0010, // Right Cmd
        0x3A => 0x0020, // Left Alt/Opt
        0x3D => 0x0040, // Right Alt/Opt
        _ => 0,
    };
    let is_down = if dev_bit != 0 && (flags_bits & DEVICE_MOD_MASK) != 0 {
        (flags_bits & dev_bit) != 0
    } else if agg_down {
        !pressed.contains(&keycode)
    } else {
        false
    };
    if is_down {
        pressed.insert(keycode);
    } else {
        pressed.remove(&keycode);
    }
    is_down
}

#[cfg(target_os = "macos")]
static SWALLOWED_MAC_KEYS: [std::sync::atomic::AtomicBool; 256] =
    [const { std::sync::atomic::AtomicBool::new(false) }; 256];

#[cfg(target_os = "macos")]
pub(super) fn drain_swallowed_mac_keys(tx: &InputHookSender) {
    use std::sync::atomic::Ordering;
    for (vk, slot) in SWALLOWED_MAC_KEYS.iter().enumerate() {
        if slot.swap(false, Ordering::SeqCst) {
            let _ = tx.send(RawInput::Key {
                code: vk as u16,
                down: false,
            });
        }
    }
}

/// Map macOS `kCGMouseEventButtonNumber` (`2` middle, `3` X1, `4` X2) to
/// `BTN_*` mask; returns `None` so unrecognized extra mouse buttons pass through.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn mac_other_mouse_button_mask(button_number: i64) -> Option<u8> {
    match button_number {
        2 => Some(tetherly_core::BTN_MIDDLE),
        3 => Some(tetherly_core::BTN_X1),
        4 => Some(tetherly_core::BTN_X2),
        _ => None,
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn start_input_hooks(_tx: InputHookSender) -> Result<HookControl, CoreError> {
    Err(CoreError::Json(
        "input hooks are currently supported on Windows and macOS".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_other_mouse_button_mask_maps_middle_x1_x2_and_ignores_unknown() {
        assert_eq!(
            mac_other_mouse_button_mask(2),
            Some(tetherly_core::BTN_MIDDLE)
        );
        assert_eq!(mac_other_mouse_button_mask(3), Some(tetherly_core::BTN_X1));
        assert_eq!(mac_other_mouse_button_mask(4), Some(tetherly_core::BTN_X2));
        assert_eq!(mac_other_mouse_button_mask(0), None);
        assert_eq!(mac_other_mouse_button_mask(1), None);
        assert_eq!(mac_other_mouse_button_mask(5), None);
    }
}
