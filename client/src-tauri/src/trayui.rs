// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Tray icon runtime: Magpie-grade warm hidden windows, focus-settle grace,
//! monotonic guards, atomic placement/resizing, and tray menu actions.
//!
//! State icon colors mirror [`tray::TrayFold`] / [`tray::TrayState`]:
//! Local (mint), Remote (amber), Paused (slate), Offline (red).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent},
    webview::PageLoadEvent,
    AppHandle, Emitter, Manager, Runtime,
};
use tauri_plugin_autostart::ManagerExt as _;

use crate::tray::{
    offline_reason_status_line, offline_reason_tooltip, TrayFold, TrayMenuState, TrayState,
};
use crate::traystate::{
    decide_panel_click, monotonic_now_ms, settle_grace_recheck_delay_ms, should_hide_on_blur,
    MonitorCache, PanelClickDecision, ShellPrefsStore, TrayClickAction, TrayDoubleGuard,
    FOCUS_SETTLE_GRACE_MS, PANEL_H, PANEL_MAX_H, PANEL_MIN_H, PANEL_W,
};
#[cfg(not(target_os = "macos"))]
use crate::traystate::{
    monitor_contains_physical_point, panel_origin_for_edge, panel_refit_in_place,
    resolve_tray_anchor_px, CachedMonitor, MonitorGeometry, PxRect, PANEL_ANCHOR, PANEL_GAP,
};

pub const MENU_PANEL: &str = "open-panel";
pub const MENU_PAIR: &str = "pair-device";
pub const MENU_RECLAIM: &str = "reclaim-input";
pub const MENU_LOCK_INPUT: &str = "lock-input";
pub const MENU_SYNC_CLIP: &str = "sync-clip";
pub const MENU_TOGGLE: &str = "toggle-share";
pub const MENU_OPEN: &str = "open-main";
pub const MENU_AUTOSTART: &str = "toggle-autostart";
pub const MENU_RECONNECT: &str = "reconnect-daemon";
pub const MENU_RESTART_DAEMON: &str = "restart-daemon";
pub const MENU_QUIT: &str = "quit";

/// Payload channel the tray uses to tell the app "user clicked pause/resume".
pub const TOGGLE_REQUEST: &str = "tetherly://toggle-share";
/// Payload channel the tray uses to tell the app "user clicked reclaim keyboard/mouse".
pub const RECLAIM_REQUEST: &str = "tetherly://reclaim-input";
/// Payload channel the tray uses to tell the app "user clicked lock/unlock local input".
pub const LOCK_INPUT_REQUEST: &str = "tetherly://lock-input";
/// Payload channel the tray uses to tell the app "user clicked sync clipboard".
pub const SYNC_CLIP_REQUEST: &str = "tetherly://sync-clip";
/// Payload channel the tray uses to tell the app "user clicked reconnect daemon".
pub const RECONNECT_REQUEST: &str = "tetherly://reconnect-daemon";
/// Payload channel the tray uses to tell the app "user clicked restart daemon service".
pub const RESTART_DAEMON_REQUEST: &str = "tetherly://restart-daemon";
/// Event emitted when a native tray action fails.
pub const TRAY_ERROR_CHANNEL: &str = "tetherly://tray-error";
/// Synthetic visibility signal pushed to a window on show/hide so WebView2 &
/// WKWebView hydrate reliably even when native `document.hidden` lags.
pub const WINDOW_VISIBILITY_CHANNEL: &str = "tetherly://window-visibility";
/// Navigation directive emitted to `"main"` (e.g. tray 1-click Remote Desktop).
pub const NAVIGATE_CHANNEL: &str = "tetherly://navigate";

/// Event emitted when `"tray-panel"` transitions between shown and hidden.
pub const TRAY_VISIBILITY_CHANNEL: &str = "tray-visibility";
/// Event emitted alongside `"tray-visibility"` when `"tray-panel"` becomes
/// visible after missing tray-relevant SSE frames while hidden.
pub const TRAY_DIRTY_CHANNEL: &str = "tray-dirty";

pub const MAIN_LABEL: &str = "main";
pub const TRAY_PANEL_LABEL: &str = "tray-panel";

static MAIN_VISIBLE: AtomicBool = AtomicBool::new(false);
static MAIN_MINIMIZED: AtomicBool = AtomicBool::new(false);
static MAIN_LOADED: AtomicBool = AtomicBool::new(false);
static TRAY_VISIBLE: AtomicBool = AtomicBool::new(false);
static MAIN_CREATING: AtomicBool = AtomicBool::new(false);
static PANEL_CREATING: AtomicBool = AtomicBool::new(false);

static LAST_BLUR_HIDE_MS: AtomicU64 = AtomicU64::new(0);
static LAST_PANEL_SHOW_MS: AtomicU64 = AtomicU64::new(0);
static PENDING_PANEL_H: AtomicU64 = AtomicU64::new(0);
static TRAY_DOUBLE: TrayDoubleGuard = TrayDoubleGuard::new();

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingNav {
    pub route: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
}

#[cfg(not(target_os = "macos"))]
#[derive(Debug, Clone, Copy)]
struct PendingPanelShow {
    cursor: (f64, f64),
    icon_rect: Option<PxRect>,
    monitor: Option<MonitorGeometry>,
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy)]
struct PendingPanelShow;

#[derive(Debug, Clone, Serialize)]
struct WindowVisibilityPayload {
    visible: bool,
}

static PENDING_PANEL_SHOW: Mutex<Option<PendingPanelShow>> = Mutex::new(None);
static PENDING_MAIN_NAV: Mutex<Option<PendingNav>> = Mutex::new(None);
static MONITOR_CACHE: MonitorCache = MonitorCache::new();

pub fn invalidate_monitor_cache() {
    MONITOR_CACHE.invalidate();
}

pub fn is_main_window_visible() -> bool {
    MAIN_VISIBLE.load(Ordering::Acquire)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn is_tray_panel_visible() -> bool {
    TRAY_VISIBLE.load(Ordering::Acquire)
}

pub fn sync_main_minimized(minimized: bool) -> bool {
    MAIN_MINIMIZED.swap(minimized, Ordering::SeqCst) != minimized
}

/// O(1) lock-free cached window visibility for [`events::emit_to_visible`] so
/// the Tokio SSE reader never blocks waiting on the main UI thread.
pub fn is_window_visible_cached(label: &str) -> bool {
    match label {
        MAIN_LABEL => MAIN_VISIBLE.load(Ordering::Acquire),
        TRAY_PANEL_LABEL => TRAY_VISIBLE.load(Ordering::Acquire),
        _ => true,
    }
}

fn emit_tray_visibility<R: Runtime>(app: &AppHandle<R>, visible: bool) {
    let _ = app.emit_to(
        TRAY_PANEL_LABEL,
        TRAY_VISIBILITY_CHANNEL,
        serde_json::json!({ "visible": visible }),
    );
}

fn sync_tray_panel_dirty<R: Runtime>(app: &AppHandle<R>) -> bool {
    if crate::events::take_tray_dirty() {
        let _ = app.emit_to(TRAY_PANEL_LABEL, TRAY_DIRTY_CHANNEL, serde_json::json!({}));
        if let Some(snap) = crate::events::latest_snapshot_event() {
            let _ = app.emit_to(TRAY_PANEL_LABEL, crate::events::EVENT_CHANNEL, snap);
        }
        true
    } else {
        false
    }
}

fn set_tray_panel_visible<R: Runtime>(app: &AppHandle<R>, visible: bool) {
    let prev = TRAY_VISIBLE.swap(visible, Ordering::AcqRel);
    if prev != visible {
        emit_tray_visibility(app, visible);
        if visible {
            let _ = sync_tray_panel_dirty(app);
        }
    }
}

pub fn set_window_visible_cached<R: Runtime>(app: &AppHandle<R>, label: &str, visible: bool) {
    match label {
        MAIN_LABEL => {
            MAIN_VISIBLE.store(visible, Ordering::Release);
            let _ = app.emit_to(
                label,
                WINDOW_VISIBILITY_CHANNEL,
                WindowVisibilityPayload { visible },
            );
        }
        TRAY_PANEL_LABEL => set_tray_panel_visible(app, visible),
        _ => {
            let _ = app.emit_to(
                label,
                WINDOW_VISIBILITY_CHANNEL,
                WindowVisibilityPayload { visible },
            );
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedTray {
    pub state: TrayState,
    pub tooltip: String,
    pub status_text: String,
    pub reclaim_enabled: bool,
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
                || (p.state == TrayState::Locked) != (next.state == TrayState::Locked)
                || (p.state == TrayState::Offline) != (next.state == TrayState::Offline),
            reclaim_enabled: p.reclaim_enabled != next.reclaim_enabled,
        },
    }
}

struct TrayDesiredState {
    fold: TrayFold,
    offline_reason: Option<crate::events::OfflineReason>,
    desired: RenderedTray,
    desired_autostart: bool,
}

struct TrayAppliedState {
    rendered: RenderedTray,
    autostart: bool,
}

/// Single-slot coalescing desired-state dispatcher: producers update `desired`
/// under `inner` without ever blocking Tokio or holding locks across OS tray
/// calls; a single scheduled main-thread callback drains the latest `desired`
/// and applies only its diff against `applied` in strict serial order.
struct TrayCoalescer {
    inner: Mutex<TrayDesiredState>,
    flush_scheduled: AtomicBool,
    applied: Mutex<TrayAppliedState>,
}

impl TrayCoalescer {
    fn new(initial: RenderedTray, autostart: bool) -> Self {
        Self {
            inner: Mutex::new(TrayDesiredState {
                fold: TrayFold::default(),
                offline_reason: None,
                desired: initial.clone(),
                desired_autostart: autostart,
            }),
            flush_scheduled: AtomicBool::new(false),
            applied: Mutex::new(TrayAppliedState {
                rendered: initial,
                autostart,
            }),
        }
    }

    fn arm_flush(&self) -> bool {
        !self.flush_scheduled.swap(true, Ordering::AcqRel)
    }

    fn force_arm_flush(&self) {
        self.flush_scheduled.store(true, Ordering::Release);
    }

    fn clear_scheduled(&self) {
        self.flush_scheduled.store(false, Ordering::Release);
    }

    fn set_autostart_label(&self, enabled: bool) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.desired_autostart == enabled {
            return false;
        }
        inner.desired_autostart = enabled;
        self.arm_flush()
    }

    fn show_action_error(&self, summary: &str) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.desired.status_text == summary {
            return false;
        }
        inner.desired.status_text = summary.to_string();
        self.arm_flush()
    }

    fn on_event(&self, link_up: bool, ty: &str, data: &serde_json::Value) -> (bool, bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let was_remote = inner.fold.state(link_up) == TrayState::Remote;
        if !inner.fold.apply(ty, data) {
            return (was_remote, false);
        }
        if link_up {
            inner.offline_reason = None;
        }
        let next = next_rendered_tray(&inner.fold, link_up, inner.offline_reason);
        let schedule = if next != inner.desired {
            inner.desired = next;
            self.arm_flush()
        } else {
            false
        };
        (was_remote, schedule)
    }

    fn on_link_detail(&self, link_up: bool, reason: Option<crate::events::OfflineReason>) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.offline_reason = if link_up { None } else { reason };
        let next = next_rendered_tray(&inner.fold, link_up, inner.offline_reason);
        if next != inner.desired {
            inner.desired = next;
            self.arm_flush()
        } else {
            false
        }
    }

    /// Compare latest `desired` against `applied` and run `apply_fn` when any
    /// field differs. Returns `true` if `applied` was contended (re-entrant
    /// main-thread pump) so the caller queues a follow-up flush.
    fn flush_with<F>(&self, apply_fn: F) -> bool
    where
        F: FnOnce(&TrayDiff, &RenderedTray, Option<bool>),
    {
        let mut applied = match self.applied.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return true,
        };
        let (next_rendered, next_autostart) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let pair = (inner.desired.clone(), inner.desired_autostart);
            // Clear while holding `inner` so no update between reading `desired`
            // and clearing `flush_scheduled` can miss scheduling a follow-up flush.
            self.flush_scheduled.store(false, Ordering::Release);
            pair
        };
        let diff = tray_render_diff(Some(&applied.rendered), &next_rendered);
        let autostart_update = (applied.autostart != next_autostart).then_some(next_autostart);
        if diff.any() || autostart_update.is_some() {
            apply_fn(&diff, &next_rendered, autostart_update);
            applied.rendered = next_rendered;
            applied.autostart = next_autostart;
        }
        false
    }
}

/// Everything the tray needs to re-render on a state change or menu toggle.
pub struct TrayUi<R: Runtime> {
    app: AppHandle<R>,
    icon_local: tauri::image::Image<'static>,
    icon_locked: tauri::image::Image<'static>,
    icon_remote: tauri::image::Image<'static>,
    icon_paused: tauri::image::Image<'static>,
    icon_offline: tauri::image::Image<'static>,
    icon: TrayIcon<R>,
    #[cfg_attr(not(windows), allow(dead_code))]
    menu: Menu<R>,
    status_item: MenuItem<R>,
    lock_item: MenuItem<R>,
    reclaim_item: MenuItem<R>,
    sync_clip_item: MenuItem<R>,
    toggle_item: MenuItem<R>,
    autostart_item: MenuItem<R>,
    #[allow(dead_code)]
    reconnect_item: MenuItem<R>,
    #[allow(dead_code)]
    restart_daemon_item: MenuItem<R>,
    coalescer: TrayCoalescer,
}

impl<R: Runtime> TrayUi<R> {
    /// Build the tray with the menu and icon set; initial state is offline
    /// until the first snapshot lands.
    pub fn build(app: &AppHandle<R>) -> tauri::Result<Self> {
        let init_menu = TrayMenuState::for_state(TrayState::Offline, false);
        let status = MenuItem::with_id(app, "status", "daemon 未连接", false, None::<&str>)?;
        let panel = MenuItem::with_id(app, MENU_PANEL, "打开快捷面板", true, None::<&str>)?;
        let open = MenuItem::with_id(app, MENU_OPEN, "打开主窗口", true, None::<&str>)?;
        let pair = MenuItem::with_id(
            app,
            MENU_PAIR,
            "配对新设备（二维码 / PIN）",
            true,
            None::<&str>,
        )?;
        let lock_item = MenuItem::with_id(
            app,
            MENU_LOCK_INPUT,
            init_menu.lock_label,
            init_menu.lock_enabled,
            None::<&str>,
        )?;
        let reclaim = MenuItem::with_id(
            app,
            MENU_RECLAIM,
            "收回键鼠",
            init_menu.reclaim_enabled,
            None::<&str>,
        )?;
        let sync_clip = MenuItem::with_id(
            app,
            MENU_SYNC_CLIP,
            "同步剪贴板",
            init_menu.sync_clip_enabled,
            None::<&str>,
        )?;
        let toggle = MenuItem::with_id(
            app,
            MENU_TOGGLE,
            init_menu.toggle_label,
            init_menu.toggle_enabled,
            None::<&str>,
        )?;
        let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
        let autostart = MenuItem::with_id(
            app,
            MENU_AUTOSTART,
            autostart_label(autostart_on),
            true,
            None::<&str>,
        )?;
        let reconnect = MenuItem::with_id(
            app,
            MENU_RECONNECT,
            "立即重连",
            init_menu.reconnect_enabled,
            None::<&str>,
        )?;
        let restart_daemon = MenuItem::with_id(
            app,
            MENU_RESTART_DAEMON,
            "重启后台服务",
            init_menu.restart_daemon_enabled,
            None::<&str>,
        )?;
        let quit = MenuItem::with_id(app, MENU_QUIT, "退出 Tetherly", true, None::<&str>)?;
        let menu = Menu::with_items(
            app,
            &[
                &status,
                &PredefinedMenuItem::separator(app)?,
                &panel,
                &open,
                &pair,
                &lock_item,
                &reclaim,
                &sync_clip,
                &toggle,
                &autostart,
                &PredefinedMenuItem::separator(app)?,
                &reconnect,
                &restart_daemon,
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
                let id = event.id();
                if id == MENU_PANEL {
                    show_panel_on_primary(app);
                } else if id == MENU_LOCK_INPUT {
                    let _ = app.emit(LOCK_INPUT_REQUEST, ());
                } else if id == MENU_RECLAIM {
                    let _ = app.emit(RECLAIM_REQUEST, ());
                } else if id == MENU_SYNC_CLIP {
                    let _ = app.emit(SYNC_CLIP_REQUEST, ());
                } else if id == MENU_TOGGLE {
                    let _ = app.emit(TOGGLE_REQUEST, ());
                } else if id == MENU_RECONNECT {
                    let _ = app.emit(RECONNECT_REQUEST, ());
                } else if id == MENU_RESTART_DAEMON {
                    let _ = app.emit(RESTART_DAEMON_REQUEST, ());
                } else if id == MENU_OPEN {
                    hide_tray_panel(app);
                    show_main_window(app, None);
                } else if id == MENU_PAIR {
                    hide_tray_panel(app);
                    show_main_window(
                        app,
                        Some(PendingNav {
                            route: "pair".to_string(),
                            peer: None,
                        }),
                    );
                } else if id == MENU_AUTOSTART {
                    toggle_autostart(app);
                } else if id == MENU_QUIT {
                    app.exit(0);
                }
            })
            .on_tray_icon_event(|tray, event| {
                let app = tray.app_handle();
                match event {
                    TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } => {
                        TRAY_DOUBLE.mark_doubled(monotonic_now_ms());
                        hide_tray_panel(app);
                        show_main_window(app, None);
                    }
                    TrayIconEvent::Click {
                        button: MouseButton::Right,
                        button_state: MouseButtonState::Down,
                        ..
                    } => {
                        hide_tray_panel(app);
                    }
                    TrayIconEvent::Click {
                        button: MouseButton::Right,
                        button_state: MouseButtonState::Up,
                        position,
                        ..
                    } => {
                        hide_tray_panel(app);
                        #[cfg(windows)]
                        {
                            use tauri::menu::ContextMenu as _;
                            let tray_hwnd = tray
                                .with_inner_tray_icon(|inner| inner.window_handle() as isize)
                                .unwrap_or(0);
                            let hmenu = app
                                .try_state::<TrayUi<R>>()
                                .and_then(|ui| ui.menu.hpopupmenu().ok())
                                .unwrap_or(0);
                            crate::traywin::request_windows_tray_context_menu(
                                tray_hwnd,
                                hmenu,
                                position.x.round() as i32,
                                position.y.round() as i32,
                            );
                        }
                        #[cfg(not(windows))]
                        let _ = position;
                    }
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        position,
                        rect,
                        ..
                    } => {
                        if TRAY_DOUBLE.swallow_trailing_click(monotonic_now_ms()) {
                            tracing::debug!(
                                "tray icon: swallowed trailing click after double-click"
                            );
                            return;
                        }
                        let action = app
                            .try_state::<ShellPrefsStore>()
                            .map(|s| s.get().tray_click)
                            .unwrap_or_default();
                        match action {
                            TrayClickAction::Window => {
                                hide_tray_panel(app);
                                show_main_window(app, None);
                            }
                            TrayClickAction::Panel => {
                                toggle_panel(app, &position, Some(&rect));
                            }
                        }
                    }
                    _ => {}
                }
            })
            .build(app)?;

        #[cfg(windows)]
        let _ = icon.with_inner_tray_icon(|inner| {
            inner.set_show_menu_on_right_click(false);
            crate::traywin::install_tray_hwnd_subclass(inner.window_handle() as isize);
        });
        #[cfg(target_os = "macos")]
        let _ = icon.with_inner_tray_icon(|inner| {
            if let Some(status_item) = inner.ns_status_item() {
                crate::traymac::register_status_item(status_item.clone());
            }
        });

        Ok(Self {
            app: app.clone(),
            icon_local: icon_for(app, TrayState::Local)?,
            icon_locked: icon_for(app, TrayState::Locked)?,
            icon_remote: icon_for(app, TrayState::Remote)?,
            icon_paused: icon_for(app, TrayState::Paused)?,
            icon_offline: icon_for(app, TrayState::Offline)?,
            icon,
            menu,
            status_item: status,
            lock_item,
            reclaim_item: reclaim,
            sync_clip_item: sync_clip,
            toggle_item: toggle,
            autostart_item: autostart,
            reconnect_item: reconnect,
            restart_daemon_item: restart_daemon,
            coalescer: TrayCoalescer::new(
                RenderedTray {
                    state: TrayState::Offline,
                    tooltip: TrayState::Offline.tooltip(None),
                    status_text: "daemon 未连接".to_string(),
                    reclaim_enabled: false,
                },
                autostart_on,
            ),
        })
    }

    fn dispatch_flush(&self) {
        let app = self.app.clone();
        let app_cb = app.clone();
        if app
            .run_on_main_thread(move || {
                if let Some(ui) = app_cb.try_state::<TrayUi<R>>() {
                    ui.flush_on_main_thread();
                }
            })
            .is_err()
        {
            self.coalescer.clear_scheduled();
        }
    }

    fn flush_on_main_thread(&self) {
        let reschedule = self.coalescer.flush_with(|diff, next, autostart_opt| {
            self.apply_diff(diff, next, autostart_opt);
        });
        if reschedule {
            self.coalescer.force_arm_flush();
            self.dispatch_flush();
        }
    }

    pub fn set_autostart_label(&self, enabled: bool) {
        if self.coalescer.set_autostart_label(enabled) {
            self.dispatch_flush();
        }
    }

    /// Surface a native tray action failure on the disabled status line until
    /// the next state render overwrites it.
    pub fn show_action_error(&self, summary: &str) {
        if self.coalescer.show_action_error(summary) {
            self.dispatch_flush();
        }
    }

    /// Hydrate initial settings from `GET /api/v1/settings` so `Paused` state
    /// shows immediately even when the initial SSE `snapshot` omits `general`.
    pub fn hydrate_settings(&self, link_up: bool, settings: &serde_json::Value) {
        let _ = self.on_event(link_up, "settings.changed", settings);
    }

    /// Fold one forwarded event frame (bare payload, §4.3) and coalesce OS tray
    /// updates onto the main thread. Returns whether the seat WAS remote.
    pub fn on_event(&self, link_up: bool, ty: &str, data: &serde_json::Value) -> bool {
        let (was_remote, schedule) = self.coalescer.on_event(link_up, ty, data);
        if schedule {
            self.dispatch_flush();
        }
        was_remote
    }

    /// The SSE link changed state; offline masks a stale fold.
    pub fn on_link(&self, up: bool) {
        if up {
            self.on_link_detail(true, None);
        } else {
            self.set_offline(None);
        }
    }

    pub fn set_offline(&self, reason: Option<crate::events::OfflineReason>) {
        self.on_link_detail(false, reason);
    }

    /// The SSE link changed state with an optional structured offline reason.
    pub fn on_link_detail(&self, up: bool, reason: Option<crate::events::OfflineReason>) {
        if self.coalescer.on_link_detail(up, reason) {
            self.dispatch_flush();
        }
    }

    fn apply_diff(&self, diff: &TrayDiff, next: &RenderedTray, autostart_opt: Option<bool>) {
        if diff.icon {
            let icon = match next.state {
                TrayState::Local => &self.icon_local,
                TrayState::Locked => &self.icon_locked,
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
            let menu_state = TrayMenuState::for_state(next.state, next.reclaim_enabled);
            let _ = self.lock_item.set_text(menu_state.lock_label);
            let _ = self.lock_item.set_enabled(menu_state.lock_enabled);
            let _ = self.toggle_item.set_text(menu_state.toggle_label);
            let _ = self.toggle_item.set_enabled(menu_state.toggle_enabled);
            let _ = self
                .sync_clip_item
                .set_enabled(menu_state.sync_clip_enabled);
        }
        if diff.reclaim_enabled {
            let menu_state = TrayMenuState::for_state(next.state, next.reclaim_enabled);
            let _ = self.reclaim_item.set_enabled(menu_state.reclaim_enabled);
        }
        if let Some(enabled) = autostart_opt {
            let _ = self.autostart_item.set_text(autostart_label(enabled));
        }
    }
}

fn next_rendered_tray(
    fold: &TrayFold,
    link_up: bool,
    offline_reason: Option<crate::events::OfflineReason>,
) -> RenderedTray {
    let state = fold.state(link_up);
    let (tooltip, status_text) = match (state, offline_reason) {
        (TrayState::Offline, Some(r)) => (
            offline_reason_tooltip(r).to_string(),
            offline_reason_status_line(r).to_string(),
        ),
        _ => (fold.tooltip_line(link_up), fold.status_line(link_up)),
    };
    RenderedTray {
        state,
        tooltip,
        status_text,
        reclaim_enabled: state == TrayState::Remote && !fold.is_target_driven(),
    }
}

/// Surface a native tray action failure via structured error log, tray status,
/// `tetherly://tray-error` event, and best-effort OS notification.
pub fn report_tray_action_failure<R: Runtime>(app: &AppHandle<R>, action: &str, detail: &str) {
    tracing::error!(action, detail, "native tray action failed");
    if let Some(ui) = app.try_state::<TrayUi<R>>() {
        ui.show_action_error(&format!("{action}失败"));
    }
    let _ = app.emit(
        TRAY_ERROR_CHANNEL,
        serde_json::json!({
            "action": action,
            "message": detail,
        }),
    );
    let notify_app = app.clone();
    let body = format!("{action}失败：{detail}");
    tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_notification::NotificationExt;
        let _ = notify_app
            .notification()
            .builder()
            .title("Tetherly")
            .body(body)
            .show();
    });
}

fn autostart_label(enabled: bool) -> &'static str {
    if enabled {
        "取消开机自启"
    } else {
        "开机自启"
    }
}

fn icon_for<R: Runtime>(
    _app: &AppHandle<R>,
    state: TrayState,
) -> tauri::Result<tauri::image::Image<'static>> {
    Ok(state.tinted_icon(crate::tray_icon_rgba()))
}

pub fn hide_instead_of_close(label: &str) -> bool {
    label == MAIN_LABEL || label == TRAY_PANEL_LABEL
}

fn encode_pending_nav(nav: PendingNav) -> Option<String> {
    serde_json::to_string(&nav).ok()
}

fn queue_pending_nav_in(pending: &Mutex<Option<PendingNav>>, nav: Option<PendingNav>) {
    if let Some(n) = nav {
        if let Ok(mut slot) = pending.lock() {
            *slot = Some(n);
        }
    }
}

fn take_pending_nav_in(loaded: &AtomicBool, pending: &Mutex<Option<PendingNav>>) -> Option<String> {
    let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
    loaded.store(true, Ordering::Release);
    slot.take().and_then(encode_pending_nav)
}

fn take_warm_nav_in(
    loaded: &AtomicBool,
    pending: &Mutex<Option<PendingNav>>,
) -> Option<PendingNav> {
    let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
    if !loaded.load(Ordering::Acquire) {
        return None;
    }
    slot.take()
}

fn reset_nav_loaded_in(loaded: &AtomicBool, pending: &Mutex<Option<PendingNav>>) {
    let _slot = pending.lock().unwrap_or_else(|e| e.into_inner());
    loaded.store(false, Ordering::Release);
}

/// Atomically mark `"main"` loaded and pull any queued cold-start navigation
/// directive so `App.svelte` never misses a startup route due to mount races.
pub fn take_pending_nav() -> Option<String> {
    take_pending_nav_in(&MAIN_LOADED, &PENDING_MAIN_NAV)
}

/// Queue navigation payload and surface `"main"`. Window creation is always
/// spawned asynchronously off tray/menu callbacks so WebView2 `wait_with_pump`
/// never blocks the event loop (`wry#583`).
pub fn show_main_window<R: Runtime>(app: &AppHandle<R>, nav: Option<PendingNav>) {
    queue_pending_nav_in(&PENDING_MAIN_NAV, nav);
    if let Some(w) = app.get_webview_window(MAIN_LABEL) {
        let app_c = app.clone();
        let _ = app.run_on_main_thread(move || {
            present_existing_main(&app_c, &w);
        });
        return;
    }
    if MAIN_CREATING.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let res = build_main_window_off_handler(&handle);
        MAIN_CREATING.store(false, Ordering::SeqCst);
        if let Some(w) = res {
            let app_m = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                present_existing_main(&app_m, &w);
            });
        }
    });
}

fn deliver_pending_nav<R: Runtime>(app: &AppHandle<R>) {
    if let Some(nav) = take_warm_nav_in(&MAIN_LOADED, &PENDING_MAIN_NAV) {
        let _ = app.emit_to(MAIN_LABEL, NAVIGATE_CHANNEL, nav);
    }
}

fn present_existing_main<R: Runtime>(app: &AppHandle<R>, w: &tauri::WebviewWindow<R>) {
    tracing::info!("main window: show");
    let was_visible = MAIN_VISIBLE.swap(true, Ordering::AcqRel);
    MAIN_MINIMIZED.store(false, Ordering::SeqCst);
    #[cfg(target_os = "macos")]
    crate::traymac::show_macos_main(app, w);
    #[cfg(windows)]
    crate::traywin::show_windows_main(w);
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
    set_window_visible_cached(app, MAIN_LABEL, true);
    if !was_visible {
        if let Some(snap) = crate::events::latest_snapshot_event() {
            let _ = app.emit_to(MAIN_LABEL, crate::events::EVENT_CHANNEL, snap);
        }
    }
    deliver_pending_nav(app);
}

fn build_main_window_off_handler<R: Runtime>(
    app: &AppHandle<R>,
) -> Option<tauri::WebviewWindow<R>> {
    tracing::info!("main window: creating from config");
    reset_nav_loaded_in(&MAIN_LOADED, &PENDING_MAIN_NAV);
    let Some(cfg) = app
        .config()
        .app
        .windows
        .iter()
        .find(|c| c.label == MAIN_LABEL)
        .cloned()
    else {
        tracing::warn!("no main window config");
        return None;
    };
    let mut builder = match tauri::WebviewWindowBuilder::from_config(app, &cfg) {
        Ok(b) => b.visible(false).accept_first_mouse(true),
        Err(e) => {
            tracing::warn!("main window config parse failed: {e}");
            return None;
        }
    };
    #[cfg(windows)]
    {
        builder = builder
            .additional_browser_args(crate::traywin::WINDOWS_WEBVIEW_ARGS)
            .background_color(crate::traywin::initial_window_bg());
    }
    let app_for_load = app.clone();
    builder = builder.on_page_load(move |_, payload| {
        if matches!(payload.event(), PageLoadEvent::Finished)
            && MAIN_VISIBLE.load(Ordering::Acquire)
        {
            set_window_visible_cached(&app_for_load, MAIN_LABEL, true);
        }
    });
    match builder.build() {
        Ok(w) => {
            #[cfg(windows)]
            crate::traywin::install_webview2_recovery(app, &w);
            Some(w)
        }
        Err(e) => {
            tracing::warn!("main window build failed: {e}");
            None
        }
    }
}

/// Flip the OS autostart entry and update the tray menu label cleanly.
pub fn toggle_autostart<R: Runtime>(app: &AppHandle<R>) {
    let mgr = app.autolaunch();
    let turn_on = !mgr.is_enabled().unwrap_or(false);
    let res = if turn_on { mgr.enable() } else { mgr.disable() };
    match res {
        Ok(_) => {
            if let Some(ui) = app.try_state::<TrayUi<R>>() {
                ui.set_autostart_label(turn_on);
            }
            tracing::info!("autostart -> {turn_on}");
        }
        Err(e) => report_tray_action_failure(app, "开机自启", &e.to_string()),
    }
}

/// Pre-warm `"tray-panel"` hidden in the background so tray clicks open
/// instantaneously without triggering `wry#583` nested WebView2 pumps.
pub fn prewarm_tray_panel<R: Runtime>(app: &AppHandle<R>) {
    let handle = app.clone();
    let delay = if cfg!(target_os = "macos") {
        Duration::from_millis(1200)
    } else {
        Duration::from_millis(150)
    };
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        if handle.get_webview_window(TRAY_PANEL_LABEL).is_some()
            || PANEL_CREATING.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let panel = build_tray_panel_off_handler(&handle);
        PANEL_CREATING.store(false, Ordering::SeqCst);
        if let Some(panel) = panel {
            let pending = PENDING_PANEL_SHOW
                .lock()
                .ok()
                .and_then(|mut slot| slot.take());
            if let Some(_req) = pending {
                let app_m = handle.clone();
                let _ = handle.run_on_main_thread(move || {
                    #[cfg(target_os = "macos")]
                    show_panel_with_geometry(&app_m, &panel);
                    #[cfg(not(target_os = "macos"))]
                    show_panel_with_geometry(
                        &app_m,
                        &panel,
                        Some(_req.cursor),
                        _req.icon_rect,
                        _req.monitor,
                    );
                });
            }
        }
    });
}

fn build_tray_panel_off_handler<R: Runtime>(app: &AppHandle<R>) -> Option<tauri::WebviewWindow<R>> {
    if let Some(w) = app.get_webview_window(TRAY_PANEL_LABEL) {
        return Some(w);
    }
    tracing::info!("tray panel: pre-warming hidden window");
    let mut b = tauri::WebviewWindowBuilder::new(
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
    .visible_on_all_workspaces(true)
    .focused(false)
    .visible(false)
    .inner_size(PANEL_W, PANEL_H);

    #[cfg(target_os = "macos")]
    {
        b = b.transparent(true);
    }
    #[cfg(windows)]
    {
        b = b
            .additional_browser_args(crate::traywin::WINDOWS_WEBVIEW_ARGS)
            .background_color(crate::traywin::initial_window_bg());
    }

    let app_for_load = app.clone();
    b = b.on_page_load(move |_, payload| {
        if matches!(payload.event(), PageLoadEvent::Finished) {
            let app_d = app_for_load.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(60)).await;
                if TRAY_VISIBLE.load(Ordering::Acquire) {
                    emit_tray_visibility(&app_d, true);
                    if !sync_tray_panel_dirty(&app_d) {
                        if let Some(snap) = crate::events::latest_snapshot_event() {
                            let _ =
                                app_d.emit_to(TRAY_PANEL_LABEL, crate::events::EVENT_CHANNEL, snap);
                        }
                    }
                    let _ = app_d.emit_to(TRAY_PANEL_LABEL, "tetherly://tray-shown", ());
                }
            });
        }
    });

    match b.build() {
        Ok(w) => {
            let w_setup = w.clone();
            let app_setup = app.clone();
            let _ = app.run_on_main_thread(move || {
                #[cfg(target_os = "macos")]
                {
                    crate::traymac::configure_macos_tray_panel(&w_setup);
                    crate::traymac::install_macos_dismiss_watchers(&app_setup);
                }
                #[cfg(windows)]
                {
                    crate::traywin::configure_windows_tray_panel(&w_setup);
                    crate::traywin::install_webview2_recovery(&app_setup, &w_setup);
                }
                let _ = (&w_setup, &app_setup);
            });

            let wh = w.clone();
            let app_for_blur = app.clone();
            w.on_window_event(move |e| match e {
                tauri::WindowEvent::Focused(false) => {
                    handle_panel_focus_loss(&app_for_blur);
                }
                tauri::WindowEvent::ScaleFactorChanged { .. } => {
                    MONITOR_CACHE.invalidate();
                }
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    hide_panel_window(&app_for_blur, &wh);
                }
                _ => {}
            });
            Some(w)
        }
        Err(e) => {
            tracing::warn!("tray panel build failed: {e}");
            None
        }
    }
}

/// Shared focus-loss handler for `WindowEvent::Focused(false)` and macOS
/// `NSApplicationDidResignActiveNotification` / `NSWorkspaceDidActivateApplicationNotification`.
pub fn handle_panel_focus_loss<R: Runtime>(app: &AppHandle<R>) {
    let Some(panel) = app.get_webview_window(TRAY_PANEL_LABEL) else {
        return;
    };
    let visible = TRAY_VISIBLE.load(Ordering::Acquire);
    let now = monotonic_now_ms();
    let last_show = LAST_PANEL_SHOW_MS.load(Ordering::SeqCst);
    if !should_hide_on_blur(visible, now, last_show, FOCUS_SETTLE_GRACE_MS) {
        tracing::debug!(
            elapsed_ms = now.saturating_sub(last_show),
            "tray panel: ignoring early blur inside focus-settle grace"
        );
        if visible {
            let delay_ms = settle_grace_recheck_delay_ms(now, last_show, FOCUS_SETTLE_GRACE_MS);
            let show_stamp = last_show;
            let app_recheck = app.clone();
            let wh_recheck = panel.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                let app_m = app_recheck.clone();
                let _ = app_recheck.run_on_main_thread(move || {
                    if !TRAY_VISIBLE.load(Ordering::Acquire) {
                        return;
                    }
                    if LAST_PANEL_SHOW_MS.load(Ordering::SeqCst) != show_stamp {
                        return;
                    }
                    if !is_panel_actually_focused(&wh_recheck) {
                        LAST_BLUR_HIDE_MS.store(monotonic_now_ms(), Ordering::SeqCst);
                        tracing::info!("tray panel: focus still lost after settle grace -> hide");
                        hide_panel_window(&app_m, &wh_recheck);
                    }
                });
            });
        }
        return;
    }
    #[cfg(windows)]
    if crate::traywin::is_window_or_child_foreground(&panel) {
        tracing::debug!("tray panel: focus moved to WebView2 child HWND, keeping open");
        return;
    }
    LAST_BLUR_HIDE_MS.store(now, Ordering::SeqCst);
    tracing::info!("tray panel: focus lost -> hide");
    hide_panel_window(app, &panel);
}

fn is_panel_actually_focused<R: Runtime>(panel: &tauri::WebviewWindow<R>) -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::traymac::is_macos_panel_key_or_front(panel)
    }
    #[cfg(windows)]
    {
        panel.is_focused().unwrap_or(false) || crate::traywin::is_window_or_child_foreground(panel)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        panel.is_focused().unwrap_or(false)
    }
}

#[cfg(not(target_os = "macos"))]
fn monitor_geometry(m: &tauri::Monitor) -> MonitorGeometry {
    let (monitor, work, scale) = monitor_rects(m);
    MonitorGeometry {
        monitor,
        work,
        scale,
    }
}

#[cfg(not(target_os = "macos"))]
fn resolve_monitor_geometry<R: Runtime>(
    app: &AppHandle<R>,
    pt: Option<(f64, f64)>,
) -> Option<MonitorGeometry> {
    let now = monotonic_now_ms();
    if let Some(hit) = MONITOR_CACHE.lookup(now, pt) {
        return Some(hit);
    }
    let primary_pos = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| (*m.position(), *m.size()));
    let monitors = app.available_monitors().ok()?;
    let cached: Vec<CachedMonitor> = monitors
        .iter()
        .map(|m| {
            let geom = monitor_geometry(m);
            let is_primary =
                primary_pos.is_some_and(|(pp, ps)| *m.position() == pp && *m.size() == ps);
            CachedMonitor { geom, is_primary }
        })
        .collect();
    if cached.is_empty() {
        return None;
    }
    MONITOR_CACHE.store(now, cached.clone());
    if let Some(p) = pt {
        if let Some(found) = cached.iter().find(|m| {
            let r = m.geom.monitor;
            monitor_contains_physical_point((r.x as i32, r.y as i32), (r.w as u32, r.h as u32), p)
        }) {
            return Some(found.geom);
        }
    }
    cached
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| cached.first())
        .map(|m| m.geom)
}

#[cfg(not(target_os = "macos"))]
fn rect_to_px(r: &tauri::Rect, scale: f64) -> PxRect {
    let pos = r.position.to_physical::<f64>(scale);
    let size = r.size.to_physical::<f64>(scale);
    PxRect {
        x: pos.x,
        y: pos.y,
        w: size.width,
        h: size.height,
    }
}

#[cfg(not(target_os = "macos"))]
fn monitor_rects(m: &tauri::Monitor) -> (PxRect, PxRect, f64) {
    let scale = m.scale_factor();
    let mp = m.position();
    let ms = m.size();
    let monitor = PxRect {
        x: f64::from(mp.x),
        y: f64::from(mp.y),
        w: f64::from(ms.width),
        h: f64::from(ms.height),
    };
    let wa = m.work_area();
    let work = PxRect {
        x: f64::from(wa.position.x),
        y: f64::from(wa.position.y),
        w: f64::from(wa.size.width),
        h: f64::from(wa.size.height),
    };
    (monitor, work, scale)
}

fn current_panel_height<R: Runtime>(panel: &tauri::WebviewWindow<R>) -> f64 {
    let pending_bits = PENDING_PANEL_H.swap(0, Ordering::SeqCst);
    if pending_bits != 0 {
        return f64::from_bits(pending_bits).clamp(PANEL_MIN_H, PANEL_MAX_H);
    }
    #[cfg(target_os = "macos")]
    if let Some(h) = crate::traymac::current_macos_panel_height() {
        return h;
    }
    panel
        .inner_size()
        .ok()
        .zip(panel.scale_factor().ok())
        .map(|(s, k)| f64::from(s.height) / k)
        .filter(|h| *h >= PANEL_MIN_H)
        .unwrap_or(PANEL_H)
}

#[cfg(target_os = "macos")]
fn show_panel_with_geometry<R: Runtime>(app: &AppHandle<R>, panel: &tauri::WebviewWindow<R>) {
    let h = current_panel_height(panel);
    let prev_show_ms = LAST_PANEL_SHOW_MS.swap(monotonic_now_ms(), Ordering::SeqCst);
    let was_visible = TRAY_VISIBLE.swap(true, Ordering::AcqRel);
    if !MAIN_VISIBLE.load(Ordering::Acquire) {
        crate::traymac::set_policy_if_needed(app, true);
    }
    if !crate::traymac::show_macos_panel(panel, h) {
        PENDING_PANEL_H.store(h.to_bits(), Ordering::SeqCst);
        LAST_PANEL_SHOW_MS.store(prev_show_ms, Ordering::SeqCst);
        TRAY_VISIBLE.store(was_visible, Ordering::Release);
        return;
    }
    if !was_visible {
        emit_tray_visibility(app, true);
        let _ = sync_tray_panel_dirty(app);
    }
    let _ = app.emit_to(TRAY_PANEL_LABEL, "tetherly://tray-shown", ());
}

#[cfg(not(target_os = "macos"))]
fn show_panel_with_geometry<R: Runtime>(
    app: &AppHandle<R>,
    panel: &tauri::WebviewWindow<R>,
    cursor: Option<(f64, f64)>,
    icon_rect: Option<PxRect>,
    cached_monitor: Option<MonitorGeometry>,
) {
    let geom = cached_monitor
        .or_else(|| resolve_monitor_geometry(app, cursor))
        .or_else(|| {
            panel
                .current_monitor()
                .ok()
                .flatten()
                .map(|m| monitor_geometry(&m))
        });
    let Some(geom) = geom else { return };
    let work = geom.work;
    let scale = geom.scale;

    let h = current_panel_height(panel);
    let (w_px, h_px) = (PANEL_W * scale, h * scale);
    let raw_anchor = cursor.unwrap_or((work.x + work.w, work.y + work.h));
    let anchor = resolve_tray_anchor_px(raw_anchor, icon_rect);
    let (x, y) = panel_origin_for_edge(
        PANEL_ANCHOR,
        geom,
        anchor,
        icon_rect,
        (w_px, h_px),
        PANEL_GAP * scale,
    );

    LAST_PANEL_SHOW_MS.store(monotonic_now_ms(), Ordering::SeqCst);
    let was_visible = TRAY_VISIBLE.swap(true, Ordering::AcqRel);

    #[cfg(windows)]
    {
        crate::traywin::show_windows_panel(
            panel,
            x.round() as i32,
            y.round() as i32,
            w_px.round() as i32,
            h_px.round() as i32,
        );
    }
    #[cfg(not(windows))]
    {
        let _ = panel.set_size(tauri::PhysicalSize::new(
            w_px.round() as u32,
            h_px.round() as u32,
        ));
        let _ = panel.set_position(tauri::PhysicalPosition::new(
            x.round() as i32,
            y.round() as i32,
        ));
        let _ = panel.show();
        let _ = panel.set_focus();
    }
    if !was_visible {
        emit_tray_visibility(app, true);
        let _ = sync_tray_panel_dirty(app);
    }
    let _ = app.emit_to(TRAY_PANEL_LABEL, "tetherly://tray-shown", ());
}

fn hide_panel_window<R: Runtime>(app: &AppHandle<R>, panel: &tauri::WebviewWindow<R>) {
    set_tray_panel_visible(app, false);
    #[cfg(windows)]
    {
        let _ = crate::traywin::hide_windows_tray_panel(panel);
    }
    #[cfg(target_os = "macos")]
    crate::traymac::hide_macos_panel(app, panel);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = panel.hide();
}

/// Refit an open panel in place when the SPA reports a new DOM height; cache
/// the target height when hidden. Keeps bottom anchored on Windows and top
/// anchored below the menu bar on macOS (Magpie `panelrefit.go`).
pub fn resize_panel<R: Runtime>(app: &AppHandle<R>, height: f64) {
    let h = height.clamp(PANEL_MIN_H, PANEL_MAX_H);
    let Some(panel) = app.get_webview_window(TRAY_PANEL_LABEL) else {
        PENDING_PANEL_H.store(h.to_bits(), Ordering::SeqCst);
        return;
    };
    if !TRAY_VISIBLE.load(Ordering::Acquire) {
        PENDING_PANEL_H.store(h.to_bits(), Ordering::SeqCst);
        return;
    }
    PENDING_PANEL_H.store(0, Ordering::SeqCst);

    #[cfg(target_os = "macos")]
    {
        let panel_m = panel.clone();
        let _ = app.run_on_main_thread(move || {
            if !TRAY_VISIBLE.load(Ordering::Acquire) {
                return;
            }
            crate::traymac::resize_macos_panel(&panel_m, h);
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let app_m = app.clone();
        let panel_m = panel.clone();
        let _ = app.run_on_main_thread(move || {
            if !TRAY_VISIBLE.load(Ordering::Acquire) {
                return;
            }
            let Ok(pos) = panel_m.outer_position() else {
                return;
            };
            let Ok(sz) = panel_m.outer_size() else {
                return;
            };
            let current = PxRect {
                x: f64::from(pos.x),
                y: f64::from(pos.y),
                w: f64::from(sz.width),
                h: f64::from(sz.height),
            };
            let geom = resolve_monitor_geometry(&app_m, Some((current.x + 1.0, current.y + 1.0)))
                .or_else(|| {
                    panel_m
                        .current_monitor()
                        .ok()
                        .flatten()
                        .map(|m| monitor_geometry(&m))
                });
            let Some(geom) = geom else {
                return;
            };
            let (mon_rect, work, scale) = (geom.monitor, geom.work, geom.scale);
            let anchor_top = crate::traystate::detect_taskbar_edge(mon_rect, work)
                == crate::traystate::TaskbarEdge::Top;
            let (nw, nh) = (PANEL_W * scale, h * scale);
            let (nx, ny) =
                panel_refit_in_place(current, work, (nw, nh), anchor_top, PANEL_GAP * scale);

            #[cfg(windows)]
            crate::traywin::resize_windows_panel_atomic(
                &panel_m,
                nx.round() as i32,
                ny.round() as i32,
                nw.round() as i32,
                nh.round() as i32,
            );
            #[cfg(not(windows))]
            {
                let _ = panel_m.set_size(tauri::PhysicalSize::new(
                    nw.round() as u32,
                    nh.round() as u32,
                ));
                let _ = panel_m.set_position(tauri::PhysicalPosition::new(
                    nx.round() as i32,
                    ny.round() as i32,
                ));
            }
        });
    }
}

/// Explicitly hide the tray popover (Esc / open-main / right-click menu).
/// Deliberately does NOT write `LAST_BLUR_HIDE_MS`, so an immediate click on
/// the tray icon afterwards opens normally.
pub fn hide_tray_panel<R: Runtime>(app: &AppHandle<R>) {
    if let Some(panel) = app.get_webview_window(TRAY_PANEL_LABEL) {
        #[cfg(target_os = "macos")]
        let visible =
            TRAY_VISIBLE.load(Ordering::Acquire) || crate::traymac::is_macos_window_open(&panel);
        #[cfg(windows)]
        let visible = TRAY_VISIBLE.load(Ordering::Acquire)
            || crate::traywin::is_windows_window_visible(&panel);
        #[cfg(not(any(target_os = "macos", windows)))]
        let visible = TRAY_VISIBLE.load(Ordering::Acquire) || panel.is_visible().unwrap_or(false);
        if visible {
            hide_panel_window(app, &panel);
        }
    }
}

/// Hide the tray popover due to external click-away / focus loss, recording
/// `LAST_BLUR_HIDE_MS` so an immediate tray-icon click up does not reopen it.
pub fn hide_tray_panel_from_blur<R: Runtime>(app: &AppHandle<R>) {
    if let Some(panel) = app.get_webview_window(TRAY_PANEL_LABEL) {
        #[cfg(target_os = "macos")]
        let visible =
            TRAY_VISIBLE.load(Ordering::Acquire) || crate::traymac::is_macos_window_open(&panel);
        #[cfg(windows)]
        let visible = TRAY_VISIBLE.load(Ordering::Acquire)
            || crate::traywin::is_windows_window_visible(&panel);
        #[cfg(not(any(target_os = "macos", windows)))]
        let visible = TRAY_VISIBLE.load(Ordering::Acquire) || panel.is_visible().unwrap_or(false);
        if visible {
            LAST_BLUR_HIDE_MS.store(monotonic_now_ms(), Ordering::SeqCst);
            hide_panel_window(app, &panel);
        }
    }
}

pub fn show_panel_on_primary<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(target_os = "macos")]
    let cursor = tauri::PhysicalPosition::new(0.0, 0.0);
    #[cfg(not(target_os = "macos"))]
    let cursor = resolve_monitor_geometry(app, None)
        .map(|g| tauri::PhysicalPosition::new(g.work.x + g.work.w - 40.0, g.work.y + 12.0))
        .unwrap_or_else(|| tauri::PhysicalPosition::new(400.0, 24.0));
    toggle_panel(app, &cursor, None);
}

/// Toggle the frameless tray panel. Uses the pre-warmed window when ready, or
/// queues an async build off the event handler (`wry#583`) if clicked early.
pub fn toggle_panel<R: Runtime>(
    app: &AppHandle<R>,
    cursor: &tauri::PhysicalPosition<f64>,
    icon_rect: Option<&tauri::Rect>,
) {
    #[cfg(target_os = "macos")]
    let _ = icon_rect;
    #[cfg(not(target_os = "macos"))]
    let monitor = resolve_monitor_geometry(app, Some((cursor.x, cursor.y)));
    #[cfg(not(target_os = "macos"))]
    let icon_px = icon_rect.and_then(|r| monitor.map(|g| rect_to_px(r, g.scale)));

    let Some(panel) = app.get_webview_window(TRAY_PANEL_LABEL) else {
        tracing::info!(
            x = cursor.x,
            y = cursor.y,
            "tray panel: click before pre-warm complete -> queuing"
        );
        if let Ok(mut slot) = PENDING_PANEL_SHOW.lock() {
            #[cfg(target_os = "macos")]
            {
                *slot = Some(PendingPanelShow);
            }
            #[cfg(not(target_os = "macos"))]
            {
                *slot = Some(PendingPanelShow {
                    cursor: (cursor.x, cursor.y),
                    icon_rect: icon_px,
                    monitor,
                });
            }
        }
        if !PANEL_CREATING.swap(true, Ordering::SeqCst) {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                let panel = build_tray_panel_off_handler(&handle);
                PANEL_CREATING.store(false, Ordering::SeqCst);
                if let Some(panel) = panel {
                    let pending = PENDING_PANEL_SHOW
                        .lock()
                        .ok()
                        .and_then(|mut slot| slot.take());
                    if let Some(_req) = pending {
                        let app_m = handle.clone();
                        let _ = handle.run_on_main_thread(move || {
                            #[cfg(target_os = "macos")]
                            show_panel_with_geometry(&app_m, &panel);
                            #[cfg(not(target_os = "macos"))]
                            show_panel_with_geometry(
                                &app_m,
                                &panel,
                                Some(_req.cursor),
                                _req.icon_rect,
                                _req.monitor,
                            );
                        });
                    }
                }
            });
        }
        return;
    };

    let now = monotonic_now_ms();
    #[cfg(target_os = "macos")]
    let visible = crate::traymac::is_macos_window_open(&panel);
    #[cfg(windows)]
    let visible = crate::traywin::is_windows_window_visible(&panel);
    #[cfg(not(any(target_os = "macos", windows)))]
    let visible = TRAY_VISIBLE.load(Ordering::Acquire) && panel.is_visible().unwrap_or(false);

    let focused = is_panel_actually_focused(&panel);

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
        PanelClickDecision::Hide => hide_panel_window(app, &panel),
        PanelClickDecision::Show => {
            #[cfg(target_os = "macos")]
            show_panel_with_geometry(app, &panel);
            #[cfg(not(target_os = "macos"))]
            show_panel_with_geometry(app, &panel, Some((cursor.x, cursor.y)), icon_px, monitor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{hide_instead_of_close, tray_render_diff, RenderedTray, TrayDiff, MAIN_LABEL};
    use crate::tray::TrayState;

    #[test]
    fn closing_main_or_panel_hides_instead_of_destroying() {
        assert!(hide_instead_of_close(MAIN_LABEL));
        assert!(hide_instead_of_close(super::TRAY_PANEL_LABEL));
        assert!(!hide_instead_of_close("other"));
    }

    #[test]
    fn tray_render_diff_skips_unchanged_fields() {
        let local = RenderedTray {
            state: TrayState::Local,
            tooltip: "Tetherly · 键鼠在本机".into(),
            status_text: "键鼠在本机".into(),
            reclaim_enabled: false,
        };
        assert_eq!(tray_render_diff(Some(&local), &local), TrayDiff::default());

        let with_peer_count = RenderedTray {
            state: TrayState::Local,
            tooltip: "Tetherly · 键鼠在本机（1 台设备在线）".into(),
            status_text: "键鼠在本机".into(),
            reclaim_enabled: false,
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
            reclaim_enabled: true,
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

        let target_driven = RenderedTray {
            state: TrayState::Remote,
            tooltip: "Tetherly · 由 win 控制本机".into(),
            status_text: "由 win 控制本机".into(),
            reclaim_enabled: false,
        };
        assert_eq!(
            tray_render_diff(Some(&remote), &target_driven),
            TrayDiff {
                icon: false,
                tooltip: true,
                status_text: true,
                toggle_state: false,
                reclaim_enabled: true,
            }
        );

        let offline = RenderedTray {
            state: TrayState::Offline,
            tooltip: "Tetherly · daemon 未连接".into(),
            status_text: "daemon 未连接".into(),
            reclaim_enabled: false,
        };
        assert!(tray_render_diff(Some(&offline), &local).toggle_state);
        assert!(tray_render_diff(Some(&local), &offline).toggle_state);
    }

    #[test]
    fn cold_start_offline_renders_reason_and_keeps_toggle_disabled() {
        let fold = crate::tray::TrayFold::default();
        let rendered =
            super::next_rendered_tray(&fold, false, Some(crate::events::OfflineReason::AuthFailed));
        assert_eq!(rendered.state, TrayState::Offline);
        assert_eq!(rendered.status_text, "daemon 鉴权失败");
        assert_eq!(rendered.tooltip, "Tetherly · daemon 鉴权失败");
        assert!(!rendered.reclaim_enabled);
        let menu = crate::tray::TrayMenuState::for_state(rendered.state, rendered.reclaim_enabled);
        assert!(!menu.toggle_enabled);
        assert!(!menu.sync_clip_enabled);
        assert!(menu.reconnect_enabled);
        assert!(menu.restart_daemon_enabled);
    }

    #[test]
    fn cold_start_pending_nav_survives_present_until_pulled_then_allows_warm_emit() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Mutex;

        let loaded = AtomicBool::new(false);
        let pending = Mutex::new(None);

        // Cold boot queues `pair`, followed by a plain show (`None`) while loading.
        super::queue_pending_nav_in(
            &pending,
            Some(super::PendingNav {
                route: "pair".into(),
                peer: None,
            }),
        );
        super::queue_pending_nav_in(&pending, None);

        // Pre-mount present must NOT consume or drop cold-start pending nav.
        assert_eq!(super::take_warm_nav_in(&loaded, &pending), None);
        assert!(!loaded.load(Ordering::Acquire));

        // Mount pulls `take_pending_nav`, atomically marking loaded and draining once.
        let pulled = super::take_pending_nav_in(&loaded, &pending).expect("cold-start nav");
        let decoded: super::PendingNav = serde_json::from_str(&pulled).unwrap();
        assert_eq!(
            decoded,
            super::PendingNav {
                route: "pair".into(),
                peer: None,
            }
        );
        assert!(loaded.load(Ordering::Acquire));
        assert_eq!(super::take_pending_nav_in(&loaded, &pending), None);

        // Once loaded, warm navigation delivers via warm emit helper.
        super::queue_pending_nav_in(
            &pending,
            Some(super::PendingNav {
                route: "remote".into(),
                peer: Some("d1".into()),
            }),
        );
        assert_eq!(
            super::take_warm_nav_in(&loaded, &pending),
            Some(super::PendingNav {
                route: "remote".into(),
                peer: Some("d1".into()),
            })
        );
        assert_eq!(super::take_pending_nav_in(&loaded, &pending), None);

        // Rebuilding the main window resets `loaded = false` cleanly.
        super::reset_nav_loaded_in(&loaded, &pending);
        assert!(!loaded.load(Ordering::Acquire));
    }

    #[test]
    fn tray_coalescer_batches_burst_to_latest_state_and_cancels_noops() {
        let initial = RenderedTray {
            state: TrayState::Offline,
            tooltip: TrayState::Offline.tooltip(None),
            status_text: "daemon 未连接".to_string(),
            reclaim_enabled: false,
        };
        let c = super::TrayCoalescer::new(initial.clone(), false);

        // Burst of transitions schedules only ONE main-thread flush.
        assert!(c.on_link_detail(true, None));
        let (was_remote, sched2) = c.on_event(
            true,
            "input.changed",
            &serde_json::json!({"seat": "remote", "peer": "d1"}),
        );
        assert!(!was_remote);
        assert!(!sched2, "already scheduled");
        let (was_remote2, sched3) = c.on_event(
            true,
            "input.changed",
            &serde_json::json!({"seat": "local", "peer": null}),
        );
        assert!(was_remote2);
        assert!(!sched3, "still coalesced into pending flush");

        let mut applies = 0usize;
        let mut applied_state = None;
        let re = c.flush_with(|_diff, next, _auto| {
            applies += 1;
            applied_state = Some(next.clone());
        });
        assert!(!re);
        assert_eq!(applies, 1, "burst must apply only once");
        assert_eq!(applied_state.unwrap().state, TrayState::Local);

        // Round-trip Remote -> Local before flush executes applies zero diffs.
        assert!(
            c.on_event(
                true,
                "input.changed",
                &serde_json::json!({"seat": "remote", "peer": "d1"}),
            )
            .1
        );
        assert!(
            !c.on_event(
                true,
                "input.changed",
                &serde_json::json!({"seat": "local", "peer": null}),
            )
            .1
        );
        let mut round_trip_applies = 0usize;
        assert!(!c.flush_with(|_, _, _| round_trip_applies += 1));
        assert_eq!(round_trip_applies, 0);
    }

    #[test]
    fn tray_coalescer_handles_mid_apply_update_reentrancy_and_error_overwrite() {
        let initial = RenderedTray {
            state: TrayState::Local,
            tooltip: TrayState::Local.tooltip(None),
            status_text: "键鼠在本机".to_string(),
            reclaim_enabled: false,
        };
        let c = super::TrayCoalescer::new(initial, false);

        assert!(c.show_action_error("同步剪贴板失败"));
        let mut seen_statuses = Vec::new();
        let mut reentrant_result = false;
        assert!(!c.flush_with(|diff, next, _| {
            assert!(diff.status_text);
            seen_statuses.push(next.status_text.clone());
            // Re-entrant flush while applying must not deadlock; returns `true` to reschedule.
            reentrant_result = c.flush_with(|_, _, _| {});
            // Producer updating desired state mid-apply arms a fresh follow-up flush.
            assert!(c.set_autostart_label(true));
            assert!(
                !c.on_event(
                    true,
                    "input.changed",
                    &serde_json::json!({"seat": "local", "peer": null}),
                )
                .1
            );
        }));
        assert!(reentrant_result);
        assert_eq!(seen_statuses, vec!["同步剪贴板失败".to_string()]);

        let mut follow_up_auto = None;
        assert!(!c.flush_with(|diff, next, auto| {
            assert!(diff.status_text);
            seen_statuses.push(next.status_text.clone());
            follow_up_auto = auto;
        }));
        assert_eq!(
            seen_statuses,
            vec!["同步剪贴板失败".to_string(), "键鼠在本机".to_string()]
        );
        assert_eq!(follow_up_auto, Some(true));
    }
}
