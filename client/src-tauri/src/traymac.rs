// SPDX-License-Identifier: Apache-2.0 OR MIT
//! macOS-native AppKit helpers ported from Magpie (`space_darwin.go`,
//! `lightweight.go`, `trayimage_darwin.go`, `app.go`).
//!
//! All NSWindow / NSApplication mutations run strictly on the main thread.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{msg_send, ClassType, MainThreadMarker};
use objc2_app_kit::{
    NSApplication, NSApplicationDidResignActiveNotification, NSColor, NSEvent, NSEventMask,
    NSRunningApplication, NSScreen, NSStatusItem, NSStatusWindowLevel, NSWindow,
    NSWindowCollectionBehavior, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSOperationQueue, NSPoint, NSRect, NSSize,
};
use tauri::{AppHandle, Manager, Runtime};

const POLICY_UNSET: u8 = 0;
const POLICY_ACCESSORY: u8 = 1;
const POLICY_REGULAR: u8 = 2;

static ACTIVATION_POLICY: AtomicU8 = AtomicU8::new(POLICY_UNSET);

struct DismissWatchers {
    mouse_monitor: Option<Retained<AnyObject>>,
    resign_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    workspace_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Drop for DismissWatchers {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        if let Some(ref monitor) = self.mouse_monitor {
            unsafe {
                NSEvent::removeMonitor(monitor);
            }
        }
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver(self.resign_observer.as_ref());
            NSWorkspace::sharedWorkspace()
                .notificationCenter()
                .removeObserver(self.workspace_observer.as_ref());
        }
    }
}

thread_local! {
    static STATUS_ITEM: RefCell<Option<Retained<NSStatusItem>>> = const { RefCell::new(None) };
    static OPEN_ANCHOR: RefCell<Option<NSRect>> = const { RefCell::new(None) };
    static WATCHERS: RefCell<Option<DismissWatchers>> = const { RefCell::new(None) };
}

fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    NSScreen::screens(mtm)
        .firstObject()
        .map(|s| s.frame().size.height)
        .or_else(|| NSScreen::mainScreen(mtm).map(|s| s.frame().size.height))
        .unwrap_or(1080.0)
}

fn logical_top_down_to_appkit_rect(
    mtm: MainThreadMarker,
    logical_x: f64,
    logical_y: f64,
    logical_w: f64,
    logical_h: f64,
) -> NSRect {
    let primary_h = primary_screen_height(mtm);
    let appkit_y = primary_h - logical_y - logical_h;
    NSRect::new(
        NSPoint::new(logical_x.round(), appkit_y.round()),
        NSSize::new(logical_w.round(), logical_h.round()),
    )
}

fn point_in_rect(pt: NSPoint, r: NSRect) -> bool {
    r.size.width > 0.0
        && r.size.height > 0.0
        && pt.x >= r.origin.x
        && pt.x <= r.origin.x + r.size.width
        && pt.y >= r.origin.y
        && pt.y <= r.origin.y + r.size.height
}

fn status_item_screen_rect(mtm: MainThreadMarker) -> Option<NSRect> {
    STATUS_ITEM.with(|slot| {
        let borrow = slot.borrow();
        let item = borrow.as_ref()?;
        let button = item.button(mtm)?;
        let bounds = button.bounds();
        let in_win = button.convertRect_toView(bounds, None);
        let win = button.window()?;
        Some(win.convertRectToScreen(in_win))
    })
}

/// Register the `NSStatusItem` owned by Tauri's tray icon (main thread) so the
/// global click monitor can distinguish clicks on Tetherly's own menu bar item
/// from clicks on other menu bar items (such as Magpie).
pub fn register_status_item(item: Retained<NSStatusItem>) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    STATUS_ITEM.with(|slot| {
        *slot.borrow_mut() = Some(item);
    });
}

/// Install macOS global mouse-down monitor + app deactivation observers once on
/// the main thread so Tetherly's tray panel immediately dismisses behind other
/// non-activating floating panels (e.g. Magpie) or when another app activates.
pub fn install_macos_dismiss_watchers<R: Runtime>(app: &AppHandle<R>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let already_installed = WATCHERS.with(|w| w.borrow().is_some());
    if already_installed {
        return;
    }

    let app_mouse = app.clone();
    let mouse_block = RcBlock::new(move |_ev: NonNull<NSEvent>| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(panel) = app_mouse.get_webview_window(crate::trayui::TRAY_PANEL_LABEL) else {
            return;
        };
        let Ok(raw) = panel.ns_window() else {
            return;
        };
        let Some(ns_win) = (unsafe { Retained::retain(raw as *mut NSWindow) }) else {
            return;
        };
        if !ns_win.isVisible() || ns_win.isMiniaturized() {
            return;
        }
        let loc = NSEvent::mouseLocation();
        if point_in_rect(loc, ns_win.frame()) {
            return;
        }
        let anchor = status_item_screen_rect(mtm).or_else(|| OPEN_ANCHOR.with(|a| *a.borrow()));
        if anchor.is_some_and(|r| point_in_rect(loc, r)) {
            return;
        }
        crate::trayui::hide_tray_panel(&app_mouse);
    });
    let mask =
        NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;
    let mouse_monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &mouse_block);

    let main_queue = NSOperationQueue::mainQueue();
    let center = NSNotificationCenter::defaultCenter();
    let app_resign = app.clone();
    let resign_block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
        if let Some(panel) = app_resign.get_webview_window(crate::trayui::TRAY_PANEL_LABEL) {
            if is_macos_window_open(&panel) {
                crate::trayui::hide_tray_panel(&app_resign);
            }
        }
    });
    let resign_observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidResignActiveNotification),
            None,
            Some(&main_queue),
            &resign_block,
        )
    };

    let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
    let app_ws = app.clone();
    let ws_block = RcBlock::new(move |notif: NonNull<NSNotification>| {
        let notif_ref = unsafe { notif.as_ref() };
        let activated = notif_ref
            .userInfo()
            .and_then(|info| {
                let key: &AnyObject = unsafe { NSWorkspaceApplicationKey }.as_super().as_super();
                info.objectForKey(key)
            })
            .and_then(|obj| obj.downcast::<NSRunningApplication>().ok());
        let current = NSRunningApplication::currentApplication();
        if activated.map(|a| a.processIdentifier()) != Some(current.processIdentifier()) {
            if let Some(panel) = app_ws.get_webview_window(crate::trayui::TRAY_PANEL_LABEL) {
                if is_macos_window_open(&panel) {
                    crate::trayui::hide_tray_panel(&app_ws);
                }
            }
        }
    });
    let workspace_observer = unsafe {
        ws_center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
            Some(&main_queue),
            &ws_block,
        )
    };

    let _ = mtm;
    WATCHERS.with(|w| {
        *w.borrow_mut() = Some(DismissWatchers {
            mouse_monitor,
            resign_observer,
            workspace_observer,
        });
    });
}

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
    let frame = logical_top_down_to_appkit_rect(mtm, logical_x, logical_y, logical_w, logical_h);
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

/// True iff the panel is visible, our app is active, and the panel is `keyWindow`.
pub fn is_macos_panel_key_or_front<R: Runtime>(panel: &tauri::WebviewWindow<R>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Ok(raw) = panel.ns_window() else {
        return false;
    };
    let Some(ns_win) = (unsafe { Retained::retain(raw as *mut NSWindow) }) else {
        return false;
    };
    if !ns_win.isVisible() || ns_win.isMiniaturized() {
        return false;
    }
    let ns_app = NSApplication::sharedApplication(mtm);
    if !ns_app.isActive() {
        return false;
    }
    ns_win.isKeyWindow()
        || ns_app
            .keyWindow()
            .is_some_and(|kw| std::ptr::eq(&*kw, &*ns_win))
}

/// Hide the macOS tray panel synchronously via `orderOut:` on the main thread.
pub fn hide_macos_panel<R: Runtime>(app: &AppHandle<R>, panel: &tauri::WebviewWindow<R>) {
    if MainThreadMarker::new().is_some() {
        if let Ok(raw) = panel.ns_window() {
            if let Some(ns_win) = unsafe { Retained::retain(raw as *mut NSWindow) } {
                ns_win.orderOut(None);
                return;
            }
        }
        let _ = panel.hide();
    } else {
        let panel_c = panel.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(raw) = panel_c.ns_window() {
                if let Some(ns_win) = unsafe { Retained::retain(raw as *mut NSWindow) } {
                    ns_win.orderOut(None);
                    return;
                }
            }
            let _ = panel_c.hide();
        });
    }
}

/// Synchronously position, activate, and bring the tray panel to front on main thread.
pub fn show_macos_panel<R: Runtime>(
    panel: &tauri::WebviewWindow<R>,
    logical_x: f64,
    logical_y: f64,
    logical_w: f64,
    logical_h: f64,
    open_anchor_logical: Option<(f64, f64, f64, f64)>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    OPEN_ANCHOR.with(|slot| {
        *slot.borrow_mut() = open_anchor_logical
            .map(|(ax, ay, aw, ah)| logical_top_down_to_appkit_rect(mtm, ax, ay, aw, ah));
    });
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
