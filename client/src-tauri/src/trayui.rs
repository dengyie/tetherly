// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Tray icon runtime: creation, real-state sync, and the menu actions.
//!
//! The icon mirrors what the event stream says (see [`tray::TrayFold`] /
//! [`tray::TrayState`]): keyboard-Local / Remote / Paused / Offline. Menu
//! items show the live peer line and let the user toggle sharing, open the
//! main window, or quit — no hardcoded "running" status (§1 problem list).
//!
//! macOS note: the template icon variant is used so the system renders it
//! correctly on light and dark menu bars.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{TrayIcon, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Runtime,
};
use tauri_plugin_autostart::ManagerExt as _;

use crate::tray::{TrayFold, TrayState};

pub const MENU_RECLAIM: &str = "reclaim-input";
pub const MENU_TOGGLE: &str = "toggle-share";
pub const MENU_OPEN: &str = "open-main";
pub const MENU_AUTOSTART: &str = "toggle-autostart";
pub const MENU_QUIT: &str = "quit";
/// Payload channel the tray uses to tell the app "user clicked pause/resume".
pub const TOGGLE_REQUEST: &str = "tetherly://toggle-share";
/// Payload channel the tray uses to tell the app "user clicked reclaim keyboard/mouse".
pub const RECLAIM_REQUEST: &str = "tetherly://reclaim-input";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedTray {
    pub state: TrayState,
    pub tooltip: String,
    pub status_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrayDiff {
    pub icon: bool,
    pub tooltip: bool,
    pub status_text: bool,
    pub toggle_state: bool,
    pub reclaim_enabled: bool,
}

impl TrayDiff {
    pub fn any(&self) -> bool {
        self.icon || self.tooltip || self.status_text || self.toggle_state || self.reclaim_enabled
    }
}

pub fn tray_render_diff(prev: Option<&RenderedTray>, next: &RenderedTray) -> TrayDiff {
    match prev {
        None => TrayDiff {
            icon: true,
            tooltip: true,
            status_text: true,
            toggle_state: true,
            reclaim_enabled: true,
        },
        Some(p) => TrayDiff {
            icon: p.state != next.state,
            tooltip: p.tooltip != next.tooltip,
            status_text: p.status_text != next.status_text,
            toggle_state: (p.state == TrayState::Paused) != (next.state == TrayState::Paused)
                || (p.state == TrayState::Offline) != (next.state == TrayState::Offline),
            reclaim_enabled: (p.state == TrayState::Remote) != (next.state == TrayState::Remote),
        },
    }
}

struct TrayInner {
    fold: TrayFold,
    last_rendered: Option<RenderedTray>,
}

/// Everything the tray needs to re-render on a state change.
pub struct TrayUi<R: Runtime> {
    icon_local: tauri::image::Image<'static>,
    icon_remote: tauri::image::Image<'static>,
    icon_paused: tauri::image::Image<'static>,
    icon_offline: tauri::image::Image<'static>,
    icon: TrayIcon<R>,
    status_item: MenuItem<R>,
    reclaim_item: MenuItem<R>,
    toggle_item: MenuItem<R>,
    inner: Mutex<TrayInner>,
}

impl<R: Runtime> TrayUi<R> {
    /// Build the tray with the menu and icon set; initial state is offline
    /// until the first snapshot lands.
    pub fn build(app: &AppHandle<R>) -> tauri::Result<Self> {
        let status = MenuItem::with_id(app, "status", "daemon 未连接", false, None::<&str>)?;
        let reclaim = MenuItem::with_id(app, MENU_RECLAIM, "收回键鼠", false, None::<&str>)?;
        let toggle = MenuItem::with_id(app, MENU_TOGGLE, "暂停共享", true, None::<&str>)?;
        let open = MenuItem::with_id(app, MENU_OPEN, "打开主窗口", true, None::<&str>)?;
        // 自启 (§6.3): label reflects the REAL OS state, refreshed on build.
        let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
        let autostart = MenuItem::with_id(
            app,
            MENU_AUTOSTART,
            if autostart_on {
                "取消开机自启"
            } else {
                "开机自启"
            },
            true,
            None::<&str>,
        )?;
        let quit = MenuItem::with_id(app, MENU_QUIT, "退出 Tetherly", true, None::<&str>)?;
        let menu = Menu::with_items(
            app,
            &[
                &status,
                &PredefinedMenuItem::separator(app)?,
                &reclaim,
                &toggle,
                &open,
                &autostart,
                &PredefinedMenuItem::separator(app)?,
                &quit,
            ],
        )?;

        let icon = TrayIconBuilder::with_id("main")
            .icon(icon_for(app, TrayState::Offline)?)
            .menu(&menu)
            .show_menu_on_left_click(false)
            .tooltip(TrayState::Offline.tooltip(None))
            .on_menu_event(|app, event| {
                if event.id() == MENU_RECLAIM {
                    let _ = app.emit(RECLAIM_REQUEST, ());
                } else if event.id() == MENU_TOGGLE {
                    let _ = app.emit(TOGGLE_REQUEST, ());
                } else if event.id() == MENU_OPEN {
                    show_main_window(app);
                } else if event.id() == MENU_AUTOSTART {
                    toggle_autostart(app);
                } else if event.id() == MENU_QUIT {
                    app.exit(0);
                }
            })
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button,
                    button_state,
                    position,
                    rect,
                    ..
                } = event
                {
                    if button == tauri::tray::MouseButton::Left
                        && button_state == tauri::tray::MouseButtonState::Up
                    {
                        // Left click toggles the panel popover (§6.3); the
                        // main window stays behind the 打开主窗口 menu item.
                        toggle_panel(tray.app_handle(), &position, Some(&rect));
                    }
                }
            })
            .build(app)?;

        Ok(Self {
            icon_local: icon_for(app, TrayState::Local)?,
            icon_remote: icon_for(app, TrayState::Remote)?,
            icon_paused: icon_for(app, TrayState::Paused)?,
            icon_offline: icon_for(app, TrayState::Offline)?,
            icon,
            status_item: status,
            reclaim_item: reclaim,
            toggle_item: toggle,
            inner: Mutex::new(TrayInner {
                fold: TrayFold::default(),
                last_rendered: Some(RenderedTray {
                    state: TrayState::Offline,
                    tooltip: TrayState::Offline.tooltip(None),
                    status_text: "daemon 未连接".to_string(),
                }),
            }),
        })
    }

    /// Fold one forwarded event frame (bare payload, §4.3) and re-render only
    /// the OS tray fields that changed. `link_up` comes from the SSE connection
    /// state. Returns whether the seat WAS remote before this frame.
    pub fn on_event(&self, link_up: bool, ty: &str, data: &serde_json::Value) -> bool {
        let mut inner = self.inner.lock().expect("tray fold");
        let was_remote = inner.fold.state(link_up) == TrayState::Remote;
        if !inner.fold.apply(ty, data) {
            return was_remote;
        }
        let next = RenderedTray {
            state: inner.fold.state(link_up),
            tooltip: inner.fold.tooltip_line(link_up),
            status_text: inner.fold.status_line(link_up),
        };
        let diff = tray_render_diff(inner.last_rendered.as_ref(), &next);
        if !diff.any() {
            return was_remote;
        }
        inner.last_rendered = Some(next.clone());
        drop(inner);
        self.apply_diff(&diff, &next);
        was_remote
    }

    /// Whether the CURRENT folded state is remote (a peer holds the wheel).
    pub fn is_remote(&self) -> bool {
        let inner = self.inner.lock().expect("tray fold");
        inner.fold.state(true) == TrayState::Remote
    }

    /// The SSE link changed state; offline masks a stale fold.
    pub fn on_link(&self, up: bool) {
        self.render(up);
    }

    fn render(&self, link_up: bool) {
        let mut inner = self.inner.lock().expect("tray fold");
        let next = RenderedTray {
            state: inner.fold.state(link_up),
            tooltip: inner.fold.tooltip_line(link_up),
            status_text: inner.fold.status_line(link_up),
        };
        let diff = tray_render_diff(inner.last_rendered.as_ref(), &next);
        if !diff.any() {
            return;
        }
        inner.last_rendered = Some(next.clone());
        drop(inner);
        self.apply_diff(&diff, &next);
    }

    fn apply_diff(&self, diff: &TrayDiff, next: &RenderedTray) {
        if diff.icon {
            let icon = match next.state {
                TrayState::Local => &self.icon_local,
                TrayState::Remote => &self.icon_remote,
                TrayState::Paused => &self.icon_paused,
                TrayState::Offline => &self.icon_offline,
            }
            .clone();
            let _ = self.icon.set_icon(Some(icon));
        }
        if diff.tooltip {
            let _ = self.icon.set_tooltip(Some(next.tooltip.as_str()));
        }
        if diff.status_text {
            let _ = self.status_item.set_text(next.status_text.as_str());
        }
        if diff.toggle_state {
            let toggle_text = match next.state {
                TrayState::Paused => "恢复共享",
                _ => "暂停共享",
            };
            let _ = self.toggle_item.set_text(toggle_text);
            let _ = self
                .toggle_item
                .set_enabled(next.state != TrayState::Offline);
        }
        if diff.reclaim_enabled {
            let _ = self
                .reclaim_item
                .set_enabled(next.state == TrayState::Remote);
        }
    }
}

fn icon_for<R: Runtime>(
    app: &AppHandle<R>,
    state: TrayState,
) -> tauri::Result<tauri::image::Image<'static>> {
    let _ = app; // reserved for future per-platform asset lookup
    Ok(state.tinted_icon(crate::tray_icon_rgba()))
}

/// Show (or focus) the main window; tray double/left click and menu share it.
/// Label of the main window declared in tauri.conf.json.
pub const MAIN_LABEL: &str = "main";

/// Whether a close request on window `label` should hide it instead (§239):
/// the main window must survive a close so 打开主窗口 / Dock / deep links can
/// bring it back — a destroyed window made those a silent no-op.
pub fn hide_instead_of_close(label: &str) -> bool {
    label == MAIN_LABEL
}

/// Reclaim the hidden `"main"` WebView after 45s so closing to tray frees
/// renderer/GPU RAM instead of keeping a hidden browser process alive 24/7.
pub const MAIN_IDLE_RECLAIM: Duration = Duration::from_secs(45);
static MAIN_HIDE_GEN: AtomicU64 = AtomicU64::new(0);

/// Schedule destruction of the hidden `"main"` window after [`MAIN_IDLE_RECLAIM`].
/// Calling [`show_main_window`] before the timer fires cancels reclamation.
pub fn schedule_main_idle_reclaim<R: Runtime>(app: &AppHandle<R>) {
    let gen_id = MAIN_HIDE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(MAIN_IDLE_RECLAIM).await;
        if MAIN_HIDE_GEN.load(Ordering::SeqCst) != gen_id {
            return;
        }
        let inner = handle.clone();
        let _ = handle.run_on_main_thread(move || {
            if MAIN_HIDE_GEN.load(Ordering::SeqCst) != gen_id {
                return;
            }
            if let Some(w) = inner.get_webview_window(MAIN_LABEL) {
                if !w.is_visible().unwrap_or(false) {
                    tracing::info!("main window: idle reclaim -> destroy");
                    let _ = w.destroy();
                }
            }
        });
    });
}

/// Surface the main window, rebuilding it from tauri.conf.json when lazy-created
/// or previously reclaimed on idle.
pub fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    MAIN_HIDE_GEN.fetch_add(1, Ordering::SeqCst);
    #[cfg(target_os = "macos")]
    let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);

    let w = match app.get_webview_window(MAIN_LABEL) {
        Some(w) => w,
        None => {
            tracing::info!("main window: creating from config");
            let Some(cfg) = app
                .config()
                .app
                .windows
                .iter()
                .find(|c| c.label == MAIN_LABEL)
                .cloned()
            else {
                tracing::warn!("no main window config");
                return;
            };
            match tauri::WebviewWindowBuilder::from_config(app, &cfg).and_then(|b| b.build()) {
                Ok(w) => w,
                Err(e) => {
                    tracing::warn!("main window rebuild failed: {e}");
                    return;
                }
            }
        }
    };
    tracing::info!("main window: show");
    let _ = w.show();
    let _ = w.unminimize();
    let _ = w.set_focus();
    #[cfg(target_os = "macos")]
    macos_activate_window(&w);
}

/// Flip the OS autostart entry and rewrite the menu label from the NEW state.
pub fn toggle_autostart<R: Runtime>(app: &AppHandle<R>) {
    let mgr = app.autolaunch();
    let turn_on = !mgr.is_enabled().unwrap_or(false);
    let res = if turn_on { mgr.enable() } else { mgr.disable() };
    match res {
        Ok(_) => {
            if let Some(item) = app.menu().and_then(|m| m.get(MENU_AUTOSTART)) {
                if let Some(mi) = item.as_menuitem() {
                    let _ = mi.set_text(if turn_on {
                        "取消开机自启"
                    } else {
                        "开机自启"
                    });
                }
            }
            tracing::info!("autostart -> {turn_on}");
        }
        Err(e) => tracing::warn!("autostart toggle failed: {e}"),
    }
}

/// Tray panel geometry (§225: Magpie-style 380-wide panel). The SPA reports
/// its content height over the tray-action channel (`resize`); the window
/// follows it within [`PANEL_MIN_H`, `PANEL_MAX_H`].
pub const PANEL_W: f64 = 380.0;
const PANEL_H: f64 = 468.0;
pub const PANEL_MIN_H: f64 = 200.0;
pub const PANEL_MAX_H: f64 = 640.0;

/// Where the tray panel hangs relative to the tray icon (§234).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAnchor {
    /// macOS: the menu bar is on top — hang below the clicked icon.
    BelowCursor,
    /// Windows: the taskbar is at the bottom — pin to the work area's
    /// bottom-right corner, above the taskbar, like Magpie/the system flyouts.
    BottomRight,
}

/// The platform's panel anchor.
pub const PANEL_ANCHOR: PanelAnchor = if cfg!(target_os = "macos") {
    PanelAnchor::BelowCursor
} else {
    PanelAnchor::BottomRight
};

/// Margin between the panel and the work-area edge, logical px.
pub const PANEL_GAP: f64 = 12.0;

/// An axis-aligned rectangle in physical pixels (a monitor's work area).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PxRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Panel top-left corner, all values physical px. Pure so tests pin the
/// geometry: the panel always lands fully inside `work` (never behind the
/// taskbar, never off-screen).
pub fn panel_origin(
    anchor: PanelAnchor,
    cursor: (f64, f64),
    work: PxRect,
    size: (f64, f64),
    gap: f64,
) -> (f64, f64) {
    let (w, h) = size;
    let max_x = (work.x + work.w - w - gap).max(work.x);
    let max_y = (work.y + work.h - h - gap).max(work.y);
    match anchor {
        PanelAnchor::BottomRight => (max_x, max_y),
        PanelAnchor::BelowCursor => (
            (cursor.0 - w / 2.0).clamp(work.x.min(max_x), max_x),
            (cursor.1 + 6.0).clamp(work.y, max_y),
        ),
    }
}

/// Label of the frameless tray status popover window.
pub const TRAY_PANEL_LABEL: &str = "tray-panel";

/// Swallows a click that lands immediately after `Focused(false)` hid the
/// popover (e.g. clicking the tray icon while open causes Windows taskbar /
/// macOS NSStatusBarButton activation to blur+hide first, then fire `Click::Up`).
pub const RETOGGLE_GUARD_MS: u64 = 300;
/// Debounces accidental rapid double-clicks on the tray icon right after open.
pub const DOUBLE_CLICK_GUARD_MS: u64 = 250;

static LAST_BLUR_HIDE_MS: AtomicU64 = AtomicU64::new(0);
static LAST_PANEL_SHOW_MS: AtomicU64 = AtomicU64::new(0);
static PANEL_HIDE_GEN: AtomicU64 = AtomicU64::new(0);
static PENDING_PANEL_H: AtomicU64 = AtomicU64::new(0);
const PANEL_IDLE_RECLAIM: Duration = Duration::from_secs(120);

fn schedule_panel_idle_reclaim<R: Runtime>(app: &AppHandle<R>) {
    let gen_id = PANEL_HIDE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(PANEL_IDLE_RECLAIM).await;
        if PANEL_HIDE_GEN.load(Ordering::SeqCst) != gen_id {
            return;
        }
        let inner = handle.clone();
        let _ = handle.run_on_main_thread(move || {
            if PANEL_HIDE_GEN.load(Ordering::SeqCst) != gen_id {
                return;
            }
            if let Some(w) = inner.get_webview_window(TRAY_PANEL_LABEL) {
                if !w.is_visible().unwrap_or(false) {
                    tracing::info!("tray panel: idle reclaim -> destroy");
                    let _ = w.destroy();
                }
            }
        });
    });
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// True when `pt` lies inside a monitor's physical bounding rectangle.
///
/// Using physical bounds directly from `available_monitors()` avoids
/// `AppHandle::monitor_from_point`, whose macOS implementation interprets inputs
/// as logical points while `TrayIconEvent::Click::position` is physical px.
pub fn monitor_contains_physical_point(
    mon_pos: (i32, i32),
    mon_size: (u32, u32),
    pt: (f64, f64),
) -> bool {
    let x0 = f64::from(mon_pos.0);
    let y0 = f64::from(mon_pos.1);
    let x1 = x0 + f64::from(mon_size.0);
    let y1 = y0 + f64::from(mon_size.1);
    pt.0 >= x0 && pt.0 < x1 && pt.1 >= y0 && pt.1 < y1
}

/// Center horizontally on the tray icon's bounding rectangle when available
/// (matching Magpie's menubar anchor) and use its bottom edge as the vertical
/// anchor; falls back to `cursor` when `icon_rect` has zero extent.
pub fn resolve_tray_anchor_px(cursor: (f64, f64), icon_rect: Option<PxRect>) -> (f64, f64) {
    match icon_rect {
        Some(r) if r.w > 0.0 && r.h > 0.0 => (r.x + r.w / 2.0, r.y + r.h),
        _ => cursor,
    }
}

fn find_monitor_for_physical_point<R: Runtime>(
    app: &AppHandle<R>,
    pt: (f64, f64),
) -> Option<tauri::Monitor> {
    app.available_monitors().ok()?.into_iter().find(|m| {
        let p = m.position();
        let s = m.size();
        monitor_contains_physical_point((p.x, p.y), (s.width, s.height), pt)
    })
}

/// Position `panel` (logical size `w`×`h`) for a tray click at `cursor`
/// (physical) and optional `icon_rect` on the monitor that contains the click
/// — falling back to the panel's current, then the primary monitor.
fn place_panel<R: Runtime>(
    app: &AppHandle<R>,
    panel: &tauri::WebviewWindow<R>,
    cursor: Option<(f64, f64)>,
    icon_rect: Option<&tauri::Rect>,
    w: f64,
    h: f64,
) {
    let monitor = cursor
        .and_then(|pt| find_monitor_for_physical_point(app, pt))
        .or_else(|| panel.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(m) = monitor else { return };
    let scale = m.scale_factor();
    let wa = m.work_area();
    let work = PxRect {
        x: f64::from(wa.position.x),
        y: f64::from(wa.position.y),
        w: f64::from(wa.size.width),
        h: f64::from(wa.size.height),
    };
    let rect_px = icon_rect.map(|r| {
        let pos = r.position.to_physical::<f64>(scale);
        let size = r.size.to_physical::<f64>(scale);
        PxRect {
            x: pos.x,
            y: pos.y,
            w: size.width,
            h: size.height,
        }
    });
    // No click (resize re-anchor): keep the current horizontal anchor.
    let raw_anchor = cursor.unwrap_or_else(|| {
        panel
            .outer_position()
            .map(|p| (f64::from(p.x) + w * scale / 2.0, f64::from(p.y) - 6.0))
            .unwrap_or((work.x + work.w, work.y))
    });
    let anchor = resolve_tray_anchor_px(raw_anchor, rect_px);
    let (x, y) = panel_origin(
        PANEL_ANCHOR,
        anchor,
        work,
        (w * scale, h * scale),
        PANEL_GAP * scale,
    );
    let _ = panel.set_position(tauri::PhysicalPosition::new(
        x.round() as i32,
        y.round() as i32,
    ));
}

/// Apply a content-reported height to the open panel and re-anchor it so a
/// bottom-anchored (Windows) panel grows upward instead of under the taskbar.
/// When hidden, defer the OS resize until the next show.
pub fn resize_panel<R: Runtime>(app: &AppHandle<R>, height: f64) {
    let h = height.clamp(PANEL_MIN_H, PANEL_MAX_H);
    let Some(panel) = app.get_webview_window(TRAY_PANEL_LABEL) else {
        PENDING_PANEL_H.store(h.to_bits(), Ordering::SeqCst);
        return;
    };
    if !panel.is_visible().unwrap_or(false) {
        PENDING_PANEL_H.store(h.to_bits(), Ordering::SeqCst);
        return;
    }
    PENDING_PANEL_H.store(0, Ordering::SeqCst);
    let _ = panel.set_size(tauri::LogicalSize::new(PANEL_W, h));
    if PANEL_ANCHOR == PanelAnchor::BottomRight {
        place_panel(app, &panel, None, None, PANEL_W, h);
    }
}

/// What a left click on the tray icon does to the panel (§238).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAction {
    Hide,
    Show,
}

/// Hide only a panel that is both visible and focused — i.e. one the user is
/// looking at. A "visible" but unfocused panel (left on another Space, behind
/// a fullscreen app, or after a missed focus-out) is re-shown instead, so a
/// click can never toggle between two invisible states.
pub fn panel_click_action(visible: bool, focused: bool) -> PanelAction {
    if visible && focused {
        PanelAction::Hide
    } else {
        PanelAction::Show
    }
}

/// Time-aware tray left-click state machine guarding against both the
/// blur-before-click reopen loop (`RETOGGLE_GUARD_MS`) and accidental Windows
/// double-clicks immediately after open (`DOUBLE_CLICK_GUARD_MS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelClickDecision {
    Show,
    Hide,
    Ignore,
}

pub fn decide_panel_click(
    visible: bool,
    focused: bool,
    now: u64,
    last_show_ms: u64,
    last_blur_hide_ms: u64,
) -> PanelClickDecision {
    if visible && last_show_ms > 0 && now.saturating_sub(last_show_ms) < DOUBLE_CLICK_GUARD_MS {
        return PanelClickDecision::Ignore;
    }
    let recent_blur =
        last_blur_hide_ms > 0 && now.saturating_sub(last_blur_hide_ms) < RETOGGLE_GUARD_MS;
    if !visible && recent_blur {
        return PanelClickDecision::Ignore;
    }
    if visible && (focused || recent_blur) {
        return PanelClickDecision::Hide;
    }
    match panel_click_action(visible, focused) {
        PanelAction::Hide => PanelClickDecision::Hide,
        PanelAction::Show => PanelClickDecision::Show,
    }
}

#[cfg(target_os = "macos")]
fn macos_activate_ns_app(app: &objc2_app_kit::NSApplication) {
    use objc2::{msg_send, sel};
    let has_activate: bool = unsafe { msg_send![app, respondsToSelector: sel!(activate)] };
    if has_activate {
        app.activate();
    } else {
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
}

#[cfg(target_os = "macos")]
fn configure_macos_tray_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>) {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSColor, NSPopUpMenuWindowLevel, NSWindow, NSWindowCollectionBehavior};

    let Ok(raw) = panel.ns_window() else {
        return;
    };
    let Some(ns_win) = (unsafe { Retained::retain(raw as *mut NSWindow) }) else {
        return;
    };
    ns_win.setLevel(NSPopUpMenuWindowLevel);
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

#[cfg(target_os = "macos")]
fn macos_activate_window<R: Runtime>(window: &tauri::WebviewWindow<R>) {
    use objc2::rc::Retained;
    use objc2_app_kit::{NSApplication, NSWindow};
    use objc2_foundation::MainThreadMarker;

    if let Some(mtm) = MainThreadMarker::new() {
        let ns_app = NSApplication::sharedApplication(mtm);
        macos_activate_ns_app(&ns_app);
    }
    if let Ok(raw) = window.ns_window() {
        if let Some(ns_win) = unsafe { Retained::retain(raw as *mut NSWindow) } {
            ns_win.makeKeyAndOrderFront(None);
            ns_win.orderFrontRegardless();
        }
    }
}

#[cfg(windows)]
fn configure_windows_tray_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>) {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut std::ffi::c_void,
            dw_attribute: u32,
            pv_attribute: *const std::ffi::c_void,
            cb_attribute: u32,
        ) -> i32;
    }
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;
    if let Ok(hwnd) = panel.hwnd() {
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd.0,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&DWMWCP_ROUND as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

fn ensure_tray_panel<R: Runtime>(app: &AppHandle<R>) -> Option<tauri::WebviewWindow<R>> {
    if let Some(w) = app.get_webview_window(TRAY_PANEL_LABEL) {
        #[cfg(target_os = "macos")]
        configure_macos_tray_panel(&w);
        return Some(w);
    }
    let b = tauri::WebviewWindowBuilder::new(
        app,
        TRAY_PANEL_LABEL,
        tauri::WebviewUrl::App("#tray".into()),
    )
    .title("Tetherly")
    .decorations(false)
    .resizable(false)
    .skip_taskbar(true)
    .shadow(true)
    .always_on_top(true)
    // §238: follow the user onto any Space (fullscreen apps live in
    // their own Spaces) instead of opening off-screen.
    .visible_on_all_workspaces(true)
    .visible(false)
    .inner_size(PANEL_W, PANEL_H);
    match b.build() {
        Ok(w) => {
            #[cfg(target_os = "macos")]
            configure_macos_tray_panel(&w);
            #[cfg(windows)]
            configure_windows_tray_panel(&w);
            let wh = w.clone();
            let app_for_blur = app.clone();
            w.on_window_event(move |e| {
                if let tauri::WindowEvent::Focused(false) = e {
                    if wh.is_visible().unwrap_or(false) {
                        LAST_BLUR_HIDE_MS.store(now_ms(), Ordering::SeqCst);
                        tracing::info!("tray panel: focus lost -> hide");
                        let _ = wh.hide();
                        schedule_panel_idle_reclaim(&app_for_blur);
                    }
                }
            });
            Some(w)
        }
        Err(e) => {
            tracing::warn!("tray panel build failed: {e}");
            None
        }
    }
}

/// Explicitly hide the tray popover (SPA close / open-main / Esc actions).
pub fn hide_tray_panel<R: Runtime>(app: &AppHandle<R>) {
    if let Some(panel) = app.get_webview_window(TRAY_PANEL_LABEL) {
        if panel.is_visible().unwrap_or(false) {
            LAST_BLUR_HIDE_MS.store(now_ms(), Ordering::SeqCst);
            let _ = panel.hide();
            schedule_panel_idle_reclaim(app);
        }
    }
}

/// Toggle the frameless tray panel. It is created lazily (and reclaimed after
/// idle hide), anchored per [`PANEL_ANCHOR`] on the monitor of the click, then
/// shown/hidden. Focus-out hides it cleanly without close+reopen flicker.
pub fn toggle_panel<R: Runtime>(
    app: &AppHandle<R>,
    cursor: &tauri::PhysicalPosition<f64>,
    icon_rect: Option<&tauri::Rect>,
) {
    let Some(panel) = ensure_tray_panel(app) else {
        return;
    };
    let now = now_ms();
    let visible = panel.is_visible().unwrap_or(false);
    let focused = panel.is_focused().unwrap_or(false);
    let last_show = LAST_PANEL_SHOW_MS.load(Ordering::SeqCst);
    let last_blur_hide = LAST_BLUR_HIDE_MS.load(Ordering::SeqCst);
    let decision = decide_panel_click(visible, focused, now, last_show, last_blur_hide);
    tracing::info!(
        visible,
        focused,
        ?decision,
        x = cursor.x,
        y = cursor.y,
        "tray panel: click"
    );
    match decision {
        PanelClickDecision::Ignore => {}
        PanelClickDecision::Hide => {
            let _ = panel.hide();
            schedule_panel_idle_reclaim(app);
        }
        PanelClickDecision::Show => {
            PANEL_HIDE_GEN.fetch_add(1, Ordering::SeqCst);
            LAST_PANEL_SHOW_MS.store(now, Ordering::SeqCst);
            #[cfg(target_os = "macos")]
            {
                let main_visible = app
                    .get_webview_window(MAIN_LABEL)
                    .and_then(|w| w.is_visible().ok())
                    .unwrap_or(false);
                if !main_visible {
                    let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                }
                configure_macos_tray_panel(&panel);
            }
            let pending_bits = PENDING_PANEL_H.swap(0, Ordering::SeqCst);
            let h = if pending_bits != 0 {
                let ph = f64::from_bits(pending_bits).clamp(PANEL_MIN_H, PANEL_MAX_H);
                let _ = panel.set_size(tauri::LogicalSize::new(PANEL_W, ph));
                ph
            } else {
                panel
                    .inner_size()
                    .ok()
                    .zip(panel.scale_factor().ok())
                    .map(|(s, k)| f64::from(s.height) / k)
                    .filter(|h| *h > 0.0)
                    .unwrap_or(PANEL_H)
            };
            place_panel(
                app,
                &panel,
                Some((cursor.x, cursor.y)),
                icon_rect,
                PANEL_W,
                h,
            );
            if let Err(e) = panel.show() {
                tracing::warn!("tray panel show failed: {e}");
            }
            if let Err(e) = panel.set_focus() {
                tracing::warn!("tray panel focus failed: {e}");
            }
            #[cfg(target_os = "macos")]
            macos_activate_window(&panel);
        }
    }
}

#[cfg(test)]
mod placement_tests {
    use super::{panel_origin, PanelAnchor, PxRect};

    // home-win: 1920×1080 screen, taskbar 48 px at the bottom → work area
    // 0,0–1920×1032 (production probe 2026-11-23).
    const WIN_WORK: PxRect = PxRect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1032.0,
    };

    #[test]
    fn windows_panel_sits_in_the_bottom_right_corner_above_the_taskbar() {
        // Click on the tray icon (inside the taskbar, y > work bottom).
        let (x, y) = panel_origin(
            PanelAnchor::BottomRight,
            (1700.0, 1056.0),
            WIN_WORK,
            (380.0, 468.0),
            12.0,
        );
        assert_eq!((x, y), (1920.0 - 380.0 - 12.0, 1032.0 - 468.0 - 12.0));
        // Fully inside the work area: nothing hidden behind the taskbar.
        assert!(y + 468.0 <= 1032.0 && x + 380.0 <= 1920.0);
    }

    #[test]
    fn windows_corner_ignores_where_on_the_taskbar_the_icon_was_clicked() {
        let a = panel_origin(
            PanelAnchor::BottomRight,
            (40.0, 1060.0),
            WIN_WORK,
            (380.0, 300.0),
            12.0,
        );
        let b = panel_origin(
            PanelAnchor::BottomRight,
            (1880.0, 1040.0),
            WIN_WORK,
            (380.0, 300.0),
            12.0,
        );
        assert_eq!(a, b);
    }

    #[test]
    fn windows_corner_respects_a_secondary_monitor_offset_and_hidpi() {
        // Monitor to the right at 150%: physical work area 1920..4800 × 0..2088.
        let work = PxRect {
            x: 1920.0,
            y: 0.0,
            w: 2880.0,
            h: 2088.0,
        };
        let (x, y) = panel_origin(
            PanelAnchor::BottomRight,
            (4500.0, 2140.0),
            work,
            (570.0, 702.0),
            18.0,
        );
        assert_eq!((x, y), (4800.0 - 570.0 - 18.0, 2088.0 - 702.0 - 18.0));
    }

    #[test]
    fn macos_panel_hangs_below_the_menubar_icon_clamped_to_the_screen() {
        let work = PxRect {
            x: 0.0,
            y: 50.0,
            w: 3024.0,
            h: 1914.0,
        };
        let (x, y) = panel_origin(
            PanelAnchor::BelowCursor,
            (1500.0, 20.0),
            work,
            (760.0, 936.0),
            12.0,
        );
        assert_eq!((x, y), (1500.0 - 380.0, 50.0));
        // An icon at the far right edge must not push the panel off-screen.
        let (x, _) = panel_origin(
            PanelAnchor::BelowCursor,
            (3010.0, 20.0),
            work,
            (760.0, 936.0),
            12.0,
        );
        assert_eq!(x, 3024.0 - 760.0 - 12.0);
    }
}

#[cfg(test)]
mod toggle_tests {
    use super::{panel_click_action, PanelAction};

    #[test]
    fn click_hides_only_a_panel_the_user_is_actually_looking_at() {
        assert_eq!(panel_click_action(true, true), PanelAction::Hide);
    }

    #[test]
    fn click_on_a_visible_but_unfocused_panel_reopens_it_instead_of_hiding() {
        // §238: a panel left "visible" off-screen (other Space / fullscreen
        // app / lost focus without the hide hook firing) must not swallow
        // the click — otherwise clicks alternate between two invisible
        // states and the tray looks dead.
        assert_eq!(panel_click_action(true, false), PanelAction::Show);
    }

    #[test]
    fn click_on_a_hidden_panel_shows_it() {
        assert_eq!(panel_click_action(false, false), PanelAction::Show);
        assert_eq!(panel_click_action(false, true), PanelAction::Show);
    }

    #[test]
    fn decide_panel_click_guards_blur_reopen_and_double_click() {
        use super::{
            decide_panel_click, monitor_contains_physical_point, resolve_tray_anchor_px,
            PanelClickDecision, PxRect, DOUBLE_CLICK_GUARD_MS, RETOGGLE_GUARD_MS,
        };
        // Normal open when hidden and no recent blur-hide
        assert_eq!(
            decide_panel_click(false, false, 10_000, 0, 0),
            PanelClickDecision::Show
        );
        // Double-click within DOUBLE_CLICK_GUARD_MS right after open is ignored
        assert_eq!(
            decide_panel_click(true, true, 10_000 + DOUBLE_CLICK_GUARD_MS - 10, 10_000, 0),
            PanelClickDecision::Ignore
        );
        // Click once settled hides an open focused panel
        assert_eq!(
            decide_panel_click(true, true, 10_000 + DOUBLE_CLICK_GUARD_MS + 50, 10_000, 0),
            PanelClickDecision::Hide
        );
        // Blur-before-click race: Windows/macOS focus-out hid panel 80ms before Click::Up -> Ignore!
        assert_eq!(
            decide_panel_click(false, false, 15_080, 10_000, 15_000),
            PanelClickDecision::Ignore
        );
        // Click AFTER RETOGGLE_GUARD_MS cleanly reopens
        assert_eq!(
            decide_panel_click(false, false, 15_000 + RETOGGLE_GUARD_MS + 1, 10_000, 15_000),
            PanelClickDecision::Show
        );
        // Unfocused visible panel without recent blur re-shows/focuses; with recent blur hides
        assert_eq!(
            decide_panel_click(true, false, 20_000, 10_000, 0),
            PanelClickDecision::Show
        );
        assert_eq!(
            decide_panel_click(true, false, 15_100, 10_000, 15_000),
            PanelClickDecision::Hide
        );

        // Physical monitor hit-testing handles macOS Retina & secondary offsets
        assert!(monitor_contains_physical_point(
            (0, 0),
            (2940, 1912),
            (1926.91, 38.82)
        ));
        assert!(!monitor_contains_physical_point(
            (0, 0),
            (2940, 1912),
            (2940.0, 38.82)
        ));
        assert!(monitor_contains_physical_point(
            (2940, 0),
            (1920, 1080),
            (2940.0, 38.82)
        ));

        // Icon-rect anchoring centers beneath the status bar icon; zero rect falls back to cursor
        assert_eq!(
            resolve_tray_anchor_px(
                (1940.0, 40.0),
                Some(PxRect {
                    x: 1910.0,
                    y: 0.0,
                    w: 44.0,
                    h: 48.0,
                }),
            ),
            (1932.0, 48.0)
        );
        assert_eq!(
            resolve_tray_anchor_px(
                (1940.0, 40.0),
                Some(PxRect {
                    x: 0.0,
                    y: 0.0,
                    w: 0.0,
                    h: 0.0,
                }),
            ),
            (1940.0, 40.0)
        );
    }
}

#[cfg(test)]
mod main_window_tests {
    use super::hide_instead_of_close;

    #[test]
    fn closing_the_main_window_hides_it_so_open_main_can_bring_it_back() {
        // §239: a destroyed "main" made 打开主窗口 a silent no-op.
        assert!(hide_instead_of_close(MAIN));
    }

    #[test]
    fn other_windows_close_normally() {
        assert!(!hide_instead_of_close("tray-panel"));
        assert!(!hide_instead_of_close("other"));
    }

    use super::MAIN_LABEL as MAIN;

    #[test]
    fn tray_render_diff_skips_unchanged_fields() {
        use super::{tray_render_diff, RenderedTray, TrayDiff};
        use crate::tray::TrayState;

        let local = RenderedTray {
            state: TrayState::Local,
            tooltip: "Tetherly · 键鼠在本机".into(),
            status_text: "键鼠在本机".into(),
        };
        assert_eq!(tray_render_diff(Some(&local), &local), TrayDiff::default());

        let with_peer_count = RenderedTray {
            state: TrayState::Local,
            tooltip: "Tetherly · 键鼠在本机（1 台设备在线）".into(),
            status_text: "键鼠在本机".into(),
        };
        assert_eq!(
            tray_render_diff(Some(&local), &with_peer_count),
            TrayDiff {
                icon: false,
                tooltip: true,
                status_text: false,
                toggle_state: false,
                reclaim_enabled: false,
            }
        );

        let remote = RenderedTray {
            state: TrayState::Remote,
            tooltip: "Tetherly · 键鼠在 win".into(),
            status_text: "键鼠在 win".into(),
        };
        assert_eq!(
            tray_render_diff(Some(&local), &remote),
            TrayDiff {
                icon: true,
                tooltip: true,
                status_text: true,
                toggle_state: false,
                reclaim_enabled: true,
            }
        );
    }
}
