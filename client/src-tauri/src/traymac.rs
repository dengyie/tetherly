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
use objc2::{define_class, msg_send, ClassType, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy,
    NSApplicationDidChangeScreenParametersNotification, NSApplicationDidResignActiveNotification,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSEvent, NSEventMask, NSPanel,
    NSPopUpMenuWindowLevel, NSResponder, NSRunningApplication, NSScreen, NSStatusItem, NSView,
    NSWindow, NSWindowCollectionBehavior, NSWindowDidResignKeyNotification, NSWindowStyleMask,
    NSWorkspace, NSWorkspaceApplicationKey, NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSOperationQueue, NSPoint, NSRect, NSSize,
};
use tauri::{AppHandle, Manager, Runtime};

use crate::traystate::{
    appkit_effective_visible_frame, appkit_panel_frame, appkit_panel_refit_in_place,
    appkit_screen_for_point, sanitize_macos_anchor_rect, AppKitRect, AppKitScreen, PANEL_GAP,
    PANEL_H, PANEL_MIN_H, PANEL_W,
};

const POLICY_UNSET: u8 = 0;
const POLICY_ACCESSORY: u8 = 1;
const POLICY_REGULAR: u8 = 2;

static ACTIVATION_POLICY: AtomicU8 = AtomicU8::new(POLICY_UNSET);

define_class!(
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "TetherlyShellTrayPanel"]
    struct TetherlyShellTrayPanel;

    impl TetherlyShellTrayPanel {
        /// Borderless panels refuse key status by default; the hosted
        /// WKWebView needs key focus for interaction and resign-key dismissal.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        /// Non-activating tray panel must never become the app's main window,
        /// avoiding Space switches back to Desktop when invoked over Fullscreen.
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }

        /// Preserve `wry#739` menu key-equivalent forwarding (e.g. `Cmd+C` on
        /// the selectable pairing PIN) after reparenting `WryWebView` out of
        /// `WryWebViewParent`, without triggering `NSPanel`'s default `Escape` close.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if let Some(menu) = MainThreadMarker::new()
                .and_then(|mtm| NSApplication::sharedApplication(mtm).mainMenu())
            {
                let _ = menu.performKeyEquivalent(event);
            }
        }
    }
);

struct MacPanelHost {
    panel: Retained<TetherlyShellTrayPanel>,
    webview: Retained<NSView>,
}

struct DismissWatchers {
    resign_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    resign_key_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    workspace_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    screen_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Drop for DismissWatchers {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        detach_mouse_monitor();
        unsafe {
            let center = NSNotificationCenter::defaultCenter();
            center.removeObserver(self.resign_observer.as_ref());
            center.removeObserver(self.resign_key_observer.as_ref());
            center.removeObserver(self.screen_observer.as_ref());
            NSWorkspace::sharedWorkspace()
                .notificationCenter()
                .removeObserver(self.workspace_observer.as_ref());
        }
    }
}

struct MouseMonitorGuard(Retained<AnyObject>);

impl Drop for MouseMonitorGuard {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_some() {
            unsafe { NSEvent::removeMonitor(&self.0) };
        }
    }
}

thread_local! {
    static STATUS_ITEM: RefCell<Option<Retained<NSStatusItem>>> = const { RefCell::new(None) };
    static OPEN_ANCHOR: RefCell<Option<NSRect>> = const { RefCell::new(None) };
    static TRAY_PANEL: RefCell<Option<MacPanelHost>> = const { RefCell::new(None) };
    static WATCHERS: RefCell<Option<DismissWatchers>> = const { RefCell::new(None) };
    static MOUSE_MONITOR: RefCell<Option<MouseMonitorGuard>> = const { RefCell::new(None) };
}

fn ns_rect_to_appkit(r: NSRect) -> AppKitRect {
    AppKitRect {
        x: r.origin.x,
        y: r.origin.y,
        w: r.size.width,
        h: r.size.height,
    }
}

fn appkit_to_ns_rect(r: AppKitRect) -> NSRect {
    NSRect::new(
        NSPoint::new(r.x.round(), r.y.round()),
        NSSize::new(r.w.round(), r.h.round()),
    )
}

fn all_appkit_screens(mtm: MainThreadMarker) -> Vec<AppKitScreen> {
    let screens = NSScreen::screens(mtm);
    (0..screens.count())
        .map(|i| {
            let s = screens.objectAtIndex(i);
            AppKitScreen {
                frame: ns_rect_to_appkit(s.frame()),
                visible_frame: ns_rect_to_appkit(s.visibleFrame()),
            }
        })
        .collect()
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

/// Register the global outside-click mouse-down monitor on demand while the
/// macOS tray panel is shown. Idempotent on the main thread.
fn attach_mouse_monitor<R: Runtime>(app: &AppHandle<R>, _mtm: MainThreadMarker) {
    let already_attached = MOUSE_MONITOR.with(|slot| slot.borrow().is_some());
    if already_attached {
        return;
    }

    let app_mouse = app.clone();
    let mouse_block = RcBlock::new(move |_ev: NonNull<NSEvent>| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let panel_frame = TRAY_PANEL.with(|slot| {
            let borrow = slot.borrow();
            let host = borrow.as_ref()?;
            if !host.panel.isVisible() || host.panel.isMiniaturized() {
                return None;
            }
            Some(host.panel.frame())
        });
        let Some(panel_frame) = panel_frame else {
            return;
        };
        let loc = NSEvent::mouseLocation();
        let on_panel = point_in_rect(loc, panel_frame);
        let on_status = status_item_screen_rect(mtm).is_some_and(|r| point_in_rect(loc, r));
        let on_open_anchor =
            OPEN_ANCHOR.with(|a| a.borrow().is_some_and(|r| point_in_rect(loc, r)));
        if on_panel || on_status || on_open_anchor {
            return;
        }
        crate::trayui::hide_tray_panel_from_blur(&app_mouse);
    });
    let mask =
        NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;
    let Some(monitor) =
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &mouse_block)
    else {
        return;
    };
    let prev = MOUSE_MONITOR.with(|slot| slot.borrow_mut().replace(MouseMonitorGuard(monitor)));
    drop(prev);
}

/// Remove any active global outside-click mouse monitor when the tray panel
/// hides. Idempotent and leak-free on the main thread.
fn detach_mouse_monitor() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let _ = MOUSE_MONITOR.try_with(|slot| {
        if let Ok(mut s) = slot.try_borrow_mut() {
            let prev = s.take();
            drop(s);
            drop(prev);
        }
    });
}

/// Install macOS app/window deactivation + screen parameter observers once on
/// the main thread. The global mouse-down monitor is attached on demand in
/// [`show_macos_panel`] and detached in [`hide_macos_panel`] so hidden tray
/// panels never incur global event tap overhead.
pub fn install_macos_dismiss_watchers<R: Runtime>(app: &AppHandle<R>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let already_installed = WATCHERS.with(|w| w.borrow().is_some());
    if already_installed {
        return;
    }

    let main_queue = NSOperationQueue::mainQueue();
    let center = NSNotificationCenter::defaultCenter();
    let app_resign = app.clone();
    let resign_block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
        crate::trayui::handle_panel_focus_loss(&app_resign);
    });
    let resign_observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidResignActiveNotification),
            None,
            Some(&main_queue),
            &resign_block,
        )
    };

    let app_resign_key = app.clone();
    let resign_key_block = RcBlock::new(move |notif: NonNull<NSNotification>| {
        let notif_ref = unsafe { notif.as_ref() };
        let Some(obj) = notif_ref.object() else {
            return;
        };
        let is_tray_panel = TRAY_PANEL.with(|slot| {
            slot.borrow().as_ref().is_some_and(|host| {
                std::ptr::eq(
                    Retained::as_ptr(&obj).cast::<()>(),
                    Retained::as_ptr(&host.panel).cast::<()>(),
                )
            })
        });
        if is_tray_panel {
            crate::trayui::handle_panel_focus_loss(&app_resign_key);
        }
    });
    let resign_key_observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWindowDidResignKeyNotification),
            None,
            Some(&main_queue),
            &resign_key_block,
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
            crate::trayui::handle_panel_focus_loss(&app_ws);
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

    let screen_block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
        OPEN_ANCHOR.with(|a| {
            *a.borrow_mut() = None;
        });
        crate::trayui::invalidate_monitor_cache();
    });
    let screen_observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            Some(&main_queue),
            &screen_block,
        )
    };

    let _ = mtm;
    WATCHERS.with(|w| {
        *w.borrow_mut() = Some(DismissWatchers {
            resign_observer,
            resign_key_observer,
            workspace_observer,
            screen_observer,
        });
    });
}

/// Seed the cached activation policy to match the policy configured on
/// `tauri::App` during `.setup()` before `tao` runs `applicationDidFinishLaunching:`.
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

fn policy_code(policy: NSApplicationActivationPolicy) -> u8 {
    if policy == NSApplicationActivationPolicy::Accessory {
        POLICY_ACCESSORY
    } else if policy == NSApplicationActivationPolicy::Regular {
        POLICY_REGULAR
    } else {
        POLICY_UNSET
    }
}

fn apply_policy_on_main(mtm: MainThreadMarker, target_accessory: bool) {
    let (want, ns_policy) = if target_accessory {
        (POLICY_ACCESSORY, NSApplicationActivationPolicy::Accessory)
    } else {
        (POLICY_REGULAR, NSApplicationActivationPolicy::Regular)
    };
    let ns_app = NSApplication::sharedApplication(mtm);
    if ns_app.activationPolicy() == ns_policy {
        ACTIVATION_POLICY.store(want, Ordering::SeqCst);
        return;
    }
    if ns_app.setActivationPolicy(ns_policy) {
        ACTIVATION_POLICY.store(want, Ordering::SeqCst);
    } else {
        let actual = policy_code(ns_app.activationPolicy());
        ACTIVATION_POLICY.store(actual, Ordering::SeqCst);
        tracing::warn!(
            target_accessory,
            actual,
            "macos: NSApplication::setActivationPolicy returned false"
        );
    }
}

/// Only invoke `setActivationPolicy:` on genuine Accessory <-> Regular
/// transitions, synchronously on the main thread so callers like
/// `show_macos_main` never race with an async `Message::SetActivationPolicy`
/// queue and rapid callers never double-fire a WindowServer policy sync.
pub fn set_policy_if_needed<R: Runtime>(app: &AppHandle<R>, target_accessory: bool) {
    if let Some(mtm) = MainThreadMarker::new() {
        apply_policy_on_main(mtm, target_accessory);
        return;
    }
    let want = if target_accessory {
        POLICY_ACCESSORY
    } else {
        POLICY_REGULAR
    };
    if ACTIVATION_POLICY.load(Ordering::SeqCst) == want {
        return;
    }
    let _ = app.run_on_main_thread(move || {
        if let Some(mtm) = MainThreadMarker::new() {
            apply_policy_on_main(mtm, target_accessory);
        }
    });
}

fn apply_tray_panel_attributes(ns_panel: &TetherlyShellTrayPanel) {
    // NSPanel::setFloatingPanel(true) resets window level back to
    // NSFloatingWindowLevel (3), so always apply it BEFORE NSPopUpMenuWindowLevel (101).
    ns_panel.setFloatingPanel(true);
    ns_panel.setBecomesKeyOnlyIfNeeded(false);
    ns_panel.setLevel(NSPopUpMenuWindowLevel);
    ns_panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Transient
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
}

fn ensure_macos_panel_host<R: Runtime>(
    webview_win: &tauri::WebviewWindow<R>,
    mtm: MainThreadMarker,
) -> Option<(Retained<TetherlyShellTrayPanel>, Retained<NSView>)> {
    if let Some(existing) = TRAY_PANEL.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|host| (host.panel.clone(), host.webview.clone()))
    }) {
        return Some(existing);
    }

    let raw = match webview_win.ns_window() {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!(%err, "macos tray panel: failed to get carrier NSWindow");
            return None;
        }
    };
    let Some(tao_win) = (unsafe { Retained::retain(raw as *mut NSWindow) }) else {
        tracing::warn!("macos tray panel: carrier NSWindow pointer was null");
        return None;
    };
    let Some(tao_content) = tao_win.contentView() else {
        tracing::warn!("macos tray panel: carrier NSWindow has no contentView");
        return None;
    };
    let subviews = tao_content.subviews();
    if subviews.count() == 0 {
        tracing::warn!("macos tray panel: carrier contentView has no WKWebView subview");
        return None;
    }
    let webview = subviews.objectAtIndex(0);

    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(PANEL_W, PANEL_H));
    let mask = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<TetherlyShellTrayPanel> = unsafe {
        msg_send![
            TetherlyShellTrayPanel::alloc(mtm),
            initWithContentRect: rect,
            styleMask: mask,
            backing: NSBackingStoreType::Buffered,
            defer: false,
        ]
    };
    unsafe {
        panel.setReleasedWhenClosed(false);
    }
    apply_tray_panel_attributes(&panel);
    panel.setMovable(false);
    panel.setHidesOnDeactivate(false);
    panel.setCanHide(false);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);

    let content = NSView::initWithFrame(NSView::alloc(mtm), rect);
    content.setWantsLayer(true);
    unsafe {
        let layer: Option<Retained<AnyObject>> = msg_send![&*content, layer];
        if let Some(layer) = layer {
            let _: () = msg_send![&*layer, setCornerRadius: 12.0f64];
            let _: () = msg_send![&*layer, setMasksToBounds: true];
        }
    }
    panel.setContentView(Some(&content));

    webview.removeFromSuperview();
    webview.setFrame(content.bounds());
    webview.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    content.addSubview(&webview);

    // Keep Tauri's carrier TaoWindow untouched and permanently ordered out.
    tao_win.orderOut(None);

    TRAY_PANEL.with(|slot| {
        *slot.borrow_mut() = Some(MacPanelHost {
            panel: panel.clone(),
            webview: webview.clone(),
        });
    });
    Some((panel, webview))
}

/// Configure the genuine macOS non-activating `NSPanel` host once (on the main thread).
pub fn configure_macos_tray_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let _ = ensure_macos_panel_host(panel, mtm);
}

/// Current logical height of the macOS `NSPanel` host, if already created.
pub fn current_macos_panel_height() -> Option<f64> {
    MainThreadMarker::new()?;
    TRAY_PANEL.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|host| host.panel.frame().size.height)
            .filter(|h| *h >= PANEL_MIN_H)
    })
}

/// Refit the macOS tray panel in place directly in AppKit's unified logical
/// point space, bypassing `tao`'s physical coordinate conversions.
pub fn resize_macos_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>, logical_h: f64) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some((ns_panel, _)) = ensure_macos_panel_host(panel, mtm) else {
        return;
    };
    let screens = all_appkit_screens(mtm);
    let current = ns_rect_to_appkit(ns_panel.frame());
    let center = (current.x + current.w / 2.0, current.y + current.h / 2.0);
    let screen_opt = appkit_screen_for_point(&screens, center).or_else(|| {
        ns_panel.screen().map(|s| AppKitScreen {
            frame: ns_rect_to_appkit(s.frame()),
            visible_frame: ns_rect_to_appkit(s.visibleFrame()),
        })
    });
    let visible_frame = screen_opt
        .map(|s| {
            let anchor = OPEN_ANCHOR
                .with(|slot| sanitize_macos_anchor_rect(s, slot.borrow().map(ns_rect_to_appkit)));
            appkit_effective_visible_frame(s, anchor)
        })
        .unwrap_or(AppKitRect {
            x: 0.0,
            y: 0.0,
            w: 1512.0,
            h: 950.0,
        });
    let next = appkit_panel_refit_in_place(current, visible_frame, (PANEL_W, logical_h), PANEL_GAP);
    ns_panel.setFrame_display(appkit_to_ns_rect(next), true);
    ns_panel.invalidateShadow();
}

/// Magpie `windowOpen`: true iff panel is visible and not miniaturized
/// (ignores ScreenCaptureKit/WindowServer occlusion so covered panels reopen).
pub fn is_macos_window_open<R: Runtime>(_panel: &tauri::WebviewWindow<R>) -> bool {
    if MainThreadMarker::new().is_none() {
        return false;
    }
    TRAY_PANEL.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|host| host.panel.isVisible() && !host.panel.isMiniaturized())
    })
}

/// True iff the panel is visible and key (checking `isVisible && isKeyWindow`
/// safely even under macOS 15/26 cooperative activation rules).
pub fn is_macos_panel_key_or_front<R: Runtime>(_panel: &tauri::WebviewWindow<R>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    TRAY_PANEL.with(|slot| {
        let borrow = slot.borrow();
        let Some(host) = borrow.as_ref() else {
            return false;
        };
        if !host.panel.isVisible() || host.panel.isMiniaturized() {
            return false;
        }
        if host.panel.isKeyWindow() {
            return true;
        }
        let ns_app = NSApplication::sharedApplication(mtm);
        ns_app.isActive()
            && ns_app.keyWindow().is_some_and(|kw| {
                std::ptr::eq(
                    Retained::as_ptr(&kw).cast::<()>(),
                    Retained::as_ptr(&host.panel).cast::<()>(),
                )
            })
    })
}

/// Hide the macOS tray panel synchronously via `orderOut:` on the main thread
/// without hiding the entire `NSApplication`.
pub fn hide_macos_panel<R: Runtime>(app: &AppHandle<R>, _panel: &tauri::WebviewWindow<R>) {
    if MainThreadMarker::new().is_some() {
        detach_mouse_monitor();
        TRAY_PANEL.with(|slot| {
            if let Some(host) = slot.borrow().as_ref() {
                host.panel.orderOut(None);
            }
        });
    } else {
        let _ = app.run_on_main_thread(move || {
            if crate::trayui::is_tray_panel_visible() {
                return;
            }
            detach_mouse_monitor();
            TRAY_PANEL.with(|slot| {
                if let Some(host) = slot.borrow().as_ref() {
                    host.panel.orderOut(None);
                }
            });
        });
    }
}

/// Synchronously position in AppKit logical point space and bring the
/// non-activating `NSPanel` tray host to front over normal or Fullscreen Spaces.
pub fn show_macos_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>, logical_h: f64) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("macos tray panel: show_macos_panel called off main thread");
        return false;
    };
    let Some((ns_panel, webview)) = ensure_macos_panel_host(panel, mtm) else {
        tracing::warn!("macos tray panel: panel host unavailable; aborting show");
        return false;
    };
    let screens = all_appkit_screens(mtm);
    let status_rect = status_item_screen_rect(mtm);
    OPEN_ANCHOR.with(|slot| {
        *slot.borrow_mut() = status_rect;
    });
    let mouse = NSEvent::mouseLocation();
    let anchor_pt = status_rect
        .map(|r| {
            (
                r.origin.x + r.size.width / 2.0,
                r.origin.y + r.size.height / 2.0,
            )
        })
        .unwrap_or((mouse.x, mouse.y));
    let screen = appkit_screen_for_point(&screens, anchor_pt).unwrap_or_else(|| {
        let main_s = NSScreen::mainScreen(mtm);
        let f = main_s
            .as_ref()
            .map(|s| ns_rect_to_appkit(s.frame()))
            .unwrap_or(AppKitRect {
                x: 0.0,
                y: 0.0,
                w: 1512.0,
                h: 982.0,
            });
        let vf = main_s
            .as_ref()
            .map(|s| ns_rect_to_appkit(s.visibleFrame()))
            .unwrap_or(AppKitRect {
                x: 0.0,
                y: 0.0,
                w: 1512.0,
                h: 950.0,
            });
        AppKitScreen {
            frame: f,
            visible_frame: vf,
        }
    });
    let anchor = sanitize_macos_anchor_rect(screen, status_rect.map(ns_rect_to_appkit));
    let effective_vf = appkit_effective_visible_frame(screen, anchor);
    let frame = appkit_panel_frame(
        effective_vf,
        anchor,
        (mouse.x, mouse.y),
        (PANEL_W, logical_h),
        6.0,
        PANEL_GAP,
    );
    apply_tray_panel_attributes(&ns_panel);
    ns_panel.setFrame_display(appkit_to_ns_rect(frame), true);
    ns_panel.invalidateShadow();
    let ns_app = NSApplication::sharedApplication(mtm);
    if ns_app.isHidden() {
        ns_app.unhideWithoutActivation();
    }
    ns_panel.orderFrontRegardless();
    ns_panel.makeKeyAndOrderFront(None);
    let needs_wv_focus = ns_panel.firstResponder().is_none_or(|fr| {
        std::ptr::eq(
            Retained::as_ptr(&fr).cast::<()>(),
            Retained::as_ptr(&ns_panel).cast::<()>(),
        )
    });
    if needs_wv_focus {
        let wv_resp: &NSResponder = &webview;
        let _ = ns_panel.makeFirstResponder(Some(wv_resp));
    }
    install_macos_dismiss_watchers(panel.app_handle());
    attach_mouse_monitor(panel.app_handle(), mtm);
    tracing::info!(
        x = frame.x,
        y = frame.y,
        w = frame.w,
        h = frame.h,
        level = ns_panel.level(),
        is_key = ns_panel.isKeyWindow(),
        is_visible = ns_panel.isVisible(),
        "macos tray panel shown"
    );
    true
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
