// SPDX-License-Identifier: Apache-2.0 OR MIT
//! macOS Hardware Cursor Shield Window and Blank Cursor Overlay.
//!
//! Aligns with Deskflow PR #10231 architecture to permanently eradicate
//! hardware cursor ghosts, imprints, or hover artifacts on macOS when
//! roaming to a secondary screen (e.g. Windows).
//!
//! 1) Transparent borderless `NSWindow` shields at `NSScreenSaverWindowLevel` (level 1000)
//!    placed over all active displays (`NSScreen.screens`).
//! 2) `ignoresMouseEvents: NO` ensures no underlying application or system UI
//!    (Dock, Menu Bar, browser, terminal) can receive mouse tracking rects or call `[NSCursor set]`.
//! 3) 16x16 transparent blank `NSCursor` deployed across AppKit cursor stack.
//! 4) Immediate destruction and cursor restoration upon entering local seat.

#[cfg(target_os = "macos")]
mod macos_impl {
    use dispatch2::DispatchQueue;
    use objc2::rc::Retained;
    use objc2::{define_class, msg_send, sel, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationOptions, NSBackingStoreType, NSColor, NSCursor,
        NSEvent, NSImage, NSResponder, NSRunningApplication, NSScreen, NSScreenSaverWindowLevel,
        NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
    };
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{
        CGDisplayBounds, CGEvent, CGEventField, CGEventTapLocation, CGEventType, CGMainDisplayID,
        CGMouseButton,
    };
    use objc2_foundation::{MainThreadMarker, NSPoint, NSSize};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
    use std::sync::Mutex;

    // Desired display state of the cursor shield overlay.
    // Prevents async/sync race conditions where hide_cursor_shields() finishes before
    // an asynchronously queued show_cursor_shields() executes, which would leave a
    // 1000-level transparent window permanently intercepting macOS mouse clicks.
    static SHIELDS_ACTIVE: AtomicBool = AtomicBool::new(false);
    static SHIELD_EPOCH: AtomicU64 = AtomicU64::new(0);
    static FOCUS_CLAIM_PENDING: AtomicBool = AtomicBool::new(false);
    // Process that was frontmost when entering Remote seat, restored on return to Local.
    static PREV_FRONT_PID: AtomicI32 = AtomicI32::new(0);

    // Raw pointers to active NSWindow instances (stored as usize) so they can be held across threads,
    // while all creation, presentation, and destruction are strictly dispatched to macOS's main queue.
    static SHIELD_WINDOWS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    define_class!(
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[name = "TetherlyFocusSinkView"]
        struct TetherlyFocusSinkView;

        impl TetherlyFocusSinkView {
            #[unsafe(method(acceptsFirstResponder))]
            fn accepts_first_responder(&self) -> bool {
                true
            }

            #[unsafe(method(keyDown:))]
            fn key_down(&self, _event: &NSEvent) {}

            #[unsafe(method(keyUp:))]
            fn key_up(&self, _event: &NSEvent) {}

            #[unsafe(method(flagsChanged:))]
            fn flags_changed(&self, _event: &NSEvent) {}

            #[unsafe(method(performKeyEquivalent:))]
            fn perform_key_equivalent(&self, _event: &NSEvent) -> bool {
                true
            }

            #[unsafe(method(mouseDown:))]
            fn mouse_down(&self, _event: &NSEvent) {
                set_blank_cursor_main(self.mtm());
            }

            #[unsafe(method(mouseUp:))]
            fn mouse_up(&self, _event: &NSEvent) {
                set_blank_cursor_main(self.mtm());
            }
        }
    );

    define_class!(
        #[unsafe(super(NSWindow))]
        #[thread_kind = MainThreadOnly]
        #[name = "TetherlyShieldWindow"]
        struct TetherlyShieldWindow;

        impl TetherlyShieldWindow {
            #[unsafe(method(canBecomeKeyWindow))]
            fn can_become_key_window(&self) -> bool {
                true
            }

            #[unsafe(method(canBecomeMainWindow))]
            fn can_become_main_window(&self) -> bool {
                false
            }
        }
    );

    fn activate_ns_app(app: &NSApplication) {
        let has_activate: bool = unsafe { msg_send![app, respondsToSelector: sel!(activate)] };
        if has_activate {
            app.activate();
        } else {
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
    }

    fn post_shield_focus_click() {
        let bounds = CGDisplayBounds(CGMainDisplayID());
        let center = CGPoint::new(
            bounds.origin.x + bounds.size.width / 2.0,
            bounds.origin.y + bounds.size.height / 2.0,
        );
        for ty in [CGEventType::LeftMouseDown, CGEventType::LeftMouseUp] {
            if let Some(ev) = CGEvent::new_mouse_event(None, ty, center, CGMouseButton::Left) {
                CGEvent::set_integer_value_field(
                    Some(&ev),
                    CGEventField::EventSourceUserData,
                    crate::platform::TETHERLY_INJECTED_MAGIC,
                );
                CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&ev));
            }
        }
    }

    /// Claim AppKit key focus onto the primary shield window while in `Remote` seat so any
    /// frontmost Mac app holding `EnableSecureEventInput()` (e.g. ZCode, password fields)
    /// receives `applicationDidResignActive:` and releases `SecureEventInput`, AND any stray
    /// non-tapped keys land harmlessly in `TetherlyFocusSinkView` instead of Mac apps.
    fn claim_shield_key_focus(
        mtm: MainThreadMarker,
        epoch: u64,
        allow_synthetic_click: bool,
        retries_left: u8,
    ) {
        if !SHIELDS_ACTIVE.load(Ordering::SeqCst) || SHIELD_EPOCH.load(Ordering::SeqCst) != epoch {
            return;
        }
        // Never steal focus or inject a synthetic click while a physical button is held
        // (e.g. Finder cross-screen file drag). Retry briefly after the gesture settles,
        // capped cleanly so long drags never spawn unbounded OS threads.
        if NSEvent::pressedMouseButtons() != 0 {
            if retries_left > 0 {
                schedule_focus_claim(epoch, 200, allow_synthetic_click, retries_left - 1);
            }
            return;
        }
        let primary_ptr = SHIELD_WINDOWS
            .lock()
            .expect("lock")
            .first()
            .copied()
            .unwrap_or(0);
        if primary_ptr == 0 {
            return;
        }
        let Some(primary) = (unsafe { Retained::retain(primary_ptr as *mut NSWindow) }) else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        activate_ns_app(&app);
        primary.makeKeyAndOrderFront(None);
        if allow_synthetic_click && !app.isActive() {
            // macOS 14/15/26 cooperative activation ignores `[NSApp activate]` when an
            // Accessory app steals from an unyielding frontmost app; clicking our level-1000
            // transparent shield causes WindowServer to transfer focus directly to us.
            post_shield_focus_click();
            activate_ns_app(&app);
            primary.makeKeyAndOrderFront(None);
            set_blank_cursor_main(mtm);
        }
    }

    fn schedule_focus_claim(
        epoch: u64,
        delay_ms: u64,
        allow_synthetic_click: bool,
        retries_left: u8,
    ) {
        if FOCUS_CLAIM_PENDING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        std::thread::Builder::new()
            .name("shield-focus".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                if !SHIELDS_ACTIVE.load(Ordering::SeqCst)
                    || SHIELD_EPOCH.load(Ordering::SeqCst) != epoch
                {
                    FOCUS_CLAIM_PENDING.store(false, Ordering::SeqCst);
                    return;
                }
                DispatchQueue::main().exec_async(move || {
                    FOCUS_CLAIM_PENDING.store(false, Ordering::SeqCst);
                    if let Some(mtm) = MainThreadMarker::new() {
                        claim_shield_key_focus(mtm, epoch, allow_synthetic_click, retries_left);
                    }
                });
            })
            .map_err(|_| FOCUS_CLAIM_PENDING.store(false, Ordering::SeqCst))
            .ok();
    }

    fn set_blank_cursor_main(mtm: MainThreadMarker) {
        thread_local! {
            static BLANK_CURSOR: std::cell::RefCell<Option<Retained<NSCursor>>> =
                const { std::cell::RefCell::new(None) };
        }
        BLANK_CURSOR.with(|cell| {
            let mut slot = cell.borrow_mut();
            let cursor = slot.get_or_insert_with(|| {
                let blank_img = NSImage::initWithSize(mtm.alloc(), NSSize::new(16.0, 16.0));
                NSCursor::initWithImage_hotSpot(mtm.alloc(), &blank_img, NSPoint::new(0.0, 0.0))
            });
            cursor.set();
        });
    }

    /// Sets blank cursor immediately if already on the main thread, or asynchronously on the main queue.
    /// This ensures the cursor image is transparent without blocking background event loops.
    pub fn set_blank_cursor_now() {
        if let Some(mtm) = MainThreadMarker::new() {
            set_blank_cursor_main(mtm);
        } else {
            DispatchQueue::main().exec_async(|| {
                if let Some(mtm) = MainThreadMarker::new() {
                    set_blank_cursor_main(mtm);
                }
            });
        }
    }

    /// v0.2.37: put the system arrow back. `show_cursor_shields` installs a
    /// blank NSCursor and nothing reset it on restore: the image only came
    /// back once a physical move crossed some app's cursor rect, so a
    /// cursor driven by an injected (remote controller) stream into the
    /// menu bar stayed invisible (production 2026-11-13 18:34:53).
    pub fn set_arrow_cursor_now() {
        if MainThreadMarker::new().is_some() {
            NSCursor::arrowCursor().set();
        } else {
            DispatchQueue::main().exec_async(|| {
                NSCursor::arrowCursor().set();
            });
        }
    }

    /// Safely invokes NSCursor::hide() on macOS's main thread.
    pub fn hide_appkit_cursor() {
        if MainThreadMarker::new().is_some() {
            NSCursor::hide();
        } else {
            DispatchQueue::main().exec_async(|| {
                NSCursor::hide();
            });
        }
    }

    /// Safely invokes NSCursor::unhide() on macOS's main thread.
    pub fn unhide_appkit_cursor() {
        if MainThreadMarker::new().is_some() {
            NSCursor::unhide();
        } else {
            DispatchQueue::main().exec_async(|| {
                NSCursor::unhide();
            });
        }
    }

    /// Destroys and removes any active shield windows (strictly on the main thread),
    /// and yields focus back to whichever Mac application was frontmost on entry.
    fn remove_cursor_shields_main(mtm: MainThreadMarker) {
        let mut shields = SHIELD_WINDOWS.lock().expect("lock");
        for &ptr in shields.iter() {
            if ptr != 0 {
                if let Some(window) = unsafe { Retained::from_raw(ptr as *mut NSWindow) } {
                    window.orderOut(None);
                    // window drops here, releasing the retained NSWindow
                }
            }
        }
        shields.clear();
        drop(shields);

        let prev_pid = PREV_FRONT_PID.swap(0, Ordering::SeqCst);
        if prev_pid > 0 && prev_pid != unsafe { libc::getpid() } {
            let app = NSApplication::sharedApplication(mtm);
            if app.isActive() {
                if let Some(prev) =
                    NSRunningApplication::runningApplicationWithProcessIdentifier(prev_pid)
                {
                    if !prev.isTerminated() {
                        let has_yield: bool = unsafe {
                            msg_send![&*app, respondsToSelector: sel!(yieldActivationToApplication:)]
                        };
                        if has_yield {
                            app.yieldActivationToApplication(&prev);
                        }
                        if !prev.activateWithOptions(NSApplicationActivationOptions::empty()) {
                            #[allow(deprecated)]
                            let _ = prev.activateWithOptions(
                                NSApplicationActivationOptions::ActivateIgnoringOtherApps,
                            );
                        }
                    }
                }
            }
        }
    }

    /// Creates and orders front full-screen borderless transparent shield windows on all displays at NSScreenSaverWindowLevel.
    pub fn show_cursor_shields() {
        SHIELDS_ACTIVE.store(true, Ordering::SeqCst);
        let epoch = SHIELD_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
        DispatchQueue::main().exec_async(move || {
            // If hide was requested in the interim, abort immediately without creating windows
            if !SHIELDS_ACTIVE.load(Ordering::SeqCst)
                || SHIELD_EPOCH.load(Ordering::SeqCst) != epoch
            {
                if let Some(mtm) = MainThreadMarker::new() {
                    remove_cursor_shields_main(mtm);
                }
                return;
            }

            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            remove_cursor_shields_main(mtm);

            if let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() {
                let pid = front.processIdentifier();
                if pid > 0 && pid != unsafe { libc::getpid() } {
                    PREV_FRONT_PID.store(pid, Ordering::SeqCst);
                }
            }

            let screens = NSScreen::screens(mtm);
            let mut new_shields = Vec::with_capacity(screens.len());

            for (idx, screen) in screens.iter().enumerate() {
                let frame = screen.frame();
                let shield: Retained<TetherlyShieldWindow> = unsafe {
                    msg_send![
                        TetherlyShieldWindow::alloc(mtm),
                        initWithContentRect: frame,
                        styleMask: NSWindowStyleMask::Borderless,
                        backing: NSBackingStoreType::Buffered,
                        defer: false,
                    ]
                };
                unsafe {
                    shield.setReleasedWhenClosed(false);
                }
                shield.setOpaque(false);
                shield.setBackgroundColor(Some(&NSColor::clearColor()));
                shield.setHasShadow(false);
                shield.setIgnoresMouseEvents(false);
                shield.setLevel(NSScreenSaverWindowLevel);
                shield.setCollectionBehavior(
                    NSWindowCollectionBehavior::CanJoinAllSpaces
                        | NSWindowCollectionBehavior::Stationary
                        | NSWindowCollectionBehavior::FullScreenAuxiliary
                        | NSWindowCollectionBehavior::IgnoresCycle,
                );
                if idx == 0 {
                    let local_rect =
                        objc2_foundation::NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
                    let sink: Retained<TetherlyFocusSinkView> = unsafe {
                        msg_send![TetherlyFocusSinkView::alloc(mtm), initWithFrame: local_rect]
                    };
                    shield.setContentView(Some(&sink));
                    let resp: &NSResponder = &sink;
                    let _ = shield.makeFirstResponder(Some(resp));
                }
                shield.setFrame_display(frame, false);
                shield.orderFrontRegardless();

                let raw = Retained::into_raw(shield.into_super()) as usize;
                new_shields.push(raw);
            }

            // Check again before committing to storage: if hide was called while creating windows, tear down immediately
            if !SHIELDS_ACTIVE.load(Ordering::SeqCst)
                || SHIELD_EPOCH.load(Ordering::SeqCst) != epoch
            {
                for &ptr in &new_shields {
                    if ptr != 0 {
                        if let Some(window) = unsafe { Retained::from_raw(ptr as *mut NSWindow) } {
                            window.orderOut(None);
                        }
                    }
                }
                return;
            }

            set_blank_cursor_main(mtm);

            {
                let mut guard = SHIELD_WINDOWS.lock().expect("lock");
                *guard = new_shields;
            }
            claim_shield_key_focus(mtm, epoch, false, 15);
            schedule_focus_claim(epoch, 30, true, 15);
        });
    }

    /// Hides and destroys all cursor shield windows, restoring underlying app interaction.
    pub fn hide_cursor_shields() {
        SHIELDS_ACTIVE.store(false, Ordering::SeqCst);
        SHIELD_EPOCH.fetch_add(1, Ordering::SeqCst);
        FOCUS_CLAIM_PENDING.store(false, Ordering::SeqCst);
        if let Some(mtm) = MainThreadMarker::new() {
            remove_cursor_shields_main(mtm);
        } else {
            DispatchQueue::main().exec_async(|| {
                if let Some(mtm) = MainThreadMarker::new() {
                    remove_cursor_shields_main(mtm);
                }
            });
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos_impl::*;

#[cfg(not(target_os = "macos"))]
pub fn set_blank_cursor_now() {}

#[cfg(not(target_os = "macos"))]
pub fn set_arrow_cursor_now() {}

#[cfg(not(target_os = "macos"))]
pub fn hide_appkit_cursor() {}

#[cfg(not(target_os = "macos"))]
pub fn unhide_appkit_cursor() {}

#[cfg(not(target_os = "macos"))]
pub fn show_cursor_shields() {}

#[cfg(not(target_os = "macos"))]
pub fn hide_cursor_shields() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cursor_shield_api_lifecycle() {
        set_blank_cursor_now();
        show_cursor_shields();
        hide_cursor_shields();
    }
}
