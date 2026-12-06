// SPDX-License-Identifier: Apache-2.0 OR MIT
//! macOS-native AppKit helpers ported from Magpie (`space_darwin.go`,
//! `lightweight.go`, `trayimage_darwin.go`, `app.go`).
//!
//! All NSWindow / NSApplication mutations run strictly on the main thread.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use objc2::rc::Retained;
use objc2::{msg_send, MainThreadMarker};
use objc2_app_kit::{
    NSApplication, NSColor, NSScreen, NSStatusWindowLevel, NSWindow, NSWindowCollectionBehavior,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use tauri::{AppHandle, Manager, Runtime};

const POLICY_UNSET: u8 = 0;
const POLICY_ACCESSORY: u8 = 1;
const POLICY_REGULAR: u8 = 2;

static ACTIVATION_POLICY: AtomicU8 = AtomicU8::new(POLICY_UNSET);

/// Record the startup activation policy once in `setup`.
pub fn record_initial_policy(is_accessory: bool) {
    ACTIVATION_POLICY.store(
        if is_accessory {
            POLICY_ACCESSORY
        } else {
            POLICY_REGULAR
        },
        Ordering::SeqCst,
    );
}

/// Only invoke `set_activation_policy` on genuine Accessory <-> Regular
/// transitions. Calling it unconditionally on every tray click triggered an
/// async WindowServer/LaunchServices policy sync that stripped panel focus
/// 200-500ms after `Show`.
pub fn set_policy_if_needed<R: Runtime>(app: &AppHandle<R>, target_accessory: bool) {
    let want = if target_accessory {
        POLICY_ACCESSORY
    } else {
        POLICY_REGULAR
    };
    if ACTIVATION_POLICY.swap(want, Ordering::SeqCst) == want {
        return;
    }
    let policy = if target_accessory {
        tauri::ActivationPolicy::Accessory
    } else {
        tauri::ActivationPolicy::Regular
    };
    let _ = app.set_activation_policy(policy);
}

/// Configure panel NSWindow once (on the main thread).
pub fn configure_macos_tray_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>) {
    let Ok(raw) = panel.ns_window() else {
        return;
    };
    let Some(ns_win) = (unsafe { Retained::retain(raw as *mut NSWindow) }) else {
        return;
    };
    // Magpie `setPanelLevel`: NSStatusWindowLevel (25) keeps the panel over
    // normal/fullscreen Spaces without fighting native menus/screenshot UI.
    ns_win.setLevel(NSStatusWindowLevel);
    ns_win.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Transient
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    ns_win.setMovable(false);
    ns_win.setHidesOnDeactivate(false);
    ns_win.setOpaque(false);
    ns_win.setBackgroundColor(Some(&NSColor::clearColor()));
    ns_win.setHasShadow(true);
    if let Some(content) = ns_win.contentView() {
        content.setWantsLayer(true);
        unsafe {
            let layer: Option<Retained<objc2::runtime::AnyObject>> = msg_send![&*content, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&*layer, setCornerRadius: 12.0f64];
                let _: () = msg_send![&*layer, setMasksToBounds: true];
            }
        }
    }
}

/// Convert top-down logical coordinates `(x, y, w, h)` to AppKit's bottom-up
/// screen coordinate space and apply `setFrame_display` synchronously on main thread.
///
/// This bypasses `tao`'s async `DispatchQueue::main` `set_position`/`set_size`
/// race and fixes mixed-DPI 2x<->1x screen coordinate mismatches.
pub fn set_panel_frame_sync<R: Runtime>(
    panel: &tauri::WebviewWindow<R>,
    logical_x: f64,
    logical_y: f64,
    logical_w: f64,
    logical_h: f64,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Ok(raw) = panel.ns_window() else {
        return;
    };
    let Some(ns_win) = (unsafe { Retained::retain(raw as *mut NSWindow) }) else {
        return;
    };
    let primary_h = NSScreen::screens(mtm)
        .firstObject()
        .map(|s| s.frame().size.height)
        .or_else(|| NSScreen::mainScreen(mtm).map(|s| s.frame().size.height))
        .unwrap_or(1080.0);
    let appkit_y = primary_h - logical_y - logical_h;
    let frame = NSRect::new(
        NSPoint::new(logical_x.round(), appkit_y.round()),
        NSSize::new(logical_w.round(), logical_h.round()),
    );
    ns_win.setFrame_display(frame, true);
}

/// Magpie `windowOpen`: true iff window is visible and not miniaturized
/// (ignores ScreenCaptureKit/WindowServer occlusion so covered panels reopen).
pub fn is_macos_window_open<R: Runtime>(panel: &tauri::WebviewWindow<R>) -> bool {
    if MainThreadMarker::new().is_none() {
        return false;
    }
    let Ok(raw) = panel.ns_window() else {
        return false;
    };
    let Some(ns_win) = (unsafe { Retained::retain(raw as *mut NSWindow) }) else {
        return false;
    };
    ns_win.isVisible() && !ns_win.isMiniaturized()
}

/// Synchronously position, activate, and bring the tray panel to front on main thread.
pub fn show_macos_panel<R: Runtime>(
    panel: &tauri::WebviewWindow<R>,
    logical_x: f64,
    logical_y: f64,
    logical_w: f64,
    logical_h: f64,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    set_panel_frame_sync(panel, logical_x, logical_y, logical_w, logical_h);
    let ns_app = NSApplication::sharedApplication(mtm);
    #[allow(deprecated)]
    ns_app.activateIgnoringOtherApps(true);
    if let Ok(raw) = panel.ns_window() {
        if let Some(ns_win) = unsafe { Retained::retain(raw as *mut NSWindow) } {
            ns_win.orderFrontRegardless();
            ns_win.makeKeyAndOrderFront(None);
        }
    }
}

/// Show and focus the main window strictly on the main thread, restoring Dock
/// presence, recovering `Cmd+H` hide, and settling onto the active Space for
/// 500ms (Magpie `space_darwin.go` `showHere`).
pub fn show_macos_main<R: Runtime>(app: &AppHandle<R>, window: &tauri::WebviewWindow<R>) {
    let app_c = app.clone();
    let win_c = window.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        set_policy_if_needed(&app_c, false);
        let ns_app = NSApplication::sharedApplication(mtm);
        ns_app.unhide(None);
        let _ = win_c.unminimize();
        let _ = win_c.show();
        if let Ok(raw) = win_c.ns_window() {
            if let Some(ns_win) = unsafe { Retained::retain(raw as *mut NSWindow) } {
                let prev = ns_win.collectionBehavior();
                ns_win.setCollectionBehavior(prev | NSWindowCollectionBehavior::MoveToActiveSpace);
                #[allow(deprecated)]
                ns_app.activateIgnoringOtherApps(true);
                ns_win.makeKeyAndOrderFront(None);
                ns_win.orderFrontRegardless();

                // Clear MoveToActiveSpace after 500ms so switching Spaces later
                // leaves the window where the user put it.
                let app_s = app_c.clone();
                let label = win_c.label().to_string();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let app_m = app_s.clone();
                    let _ = app_s.run_on_main_thread(move || {
                        if let Some(w) = app_m.get_webview_window(&label) {
                            if let Ok(raw) = w.ns_window() {
                                if let Some(ns_win) =
                                    unsafe { Retained::retain(raw as *mut NSWindow) }
                                {
                                    let b = ns_win.collectionBehavior();
                                    ns_win.setCollectionBehavior(
                                        b & !NSWindowCollectionBehavior::MoveToActiveSpace,
                                    );
                                }
                            }
                        }
                    });
                });
            }
        }
    });
}
