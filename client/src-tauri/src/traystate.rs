// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Pure state machines, monotonic timers, panel placement geometry, and
//! persisted shell preferences for the desktop tray.
//!
//! Kept free of Tauri/OS window handles so unit tests exercise every Windows
//! and macOS edge case (early blur, double-click trailing release, overflow
//! flyout, mixed-DPI clamping, and in-place DOM resize refit) deterministically.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Tray panel logical dimensions (380px Magpie-style compact card).
pub const PANEL_W: f64 = 380.0;
pub const PANEL_H: f64 = 468.0;
pub const PANEL_MIN_H: f64 = 200.0;
pub const PANEL_MAX_H: f64 = 640.0;
pub const PANEL_GAP: f64 = 12.0;

/// Grace window immediately after showing the tray panel during which OS
/// focus-out noise (Windows overflow flyout teardown / WebView2 child HWND
/// focus handoff / macOS activation bounce) does NOT auto-hide the panel.
pub const WIN_FOCUS_SETTLE_GRACE_MS: u64 = 350;
pub const MAC_FOCUS_SETTLE_GRACE_MS: u64 = 450;

pub const FOCUS_SETTLE_GRACE_MS: u64 = if cfg!(target_os = "macos") {
    MAC_FOCUS_SETTLE_GRACE_MS
} else {
    WIN_FOCUS_SETTLE_GRACE_MS
};

/// Swallows a click landing immediately after a real focus-lost hide
/// (clicking the tray icon while open causes focus-out to hide first, then
/// `Click::Up` arrives). Explicit hides (Esc / open-main) must NOT arm this.
pub const RETOGGLE_GUARD_MS: u64 = 250;
/// Debounces rapid duplicate clicks on an already open and focused panel.
pub const DOUBLE_CLICK_GUARD_MS: u64 = 250;
/// Window in which the trailing `WM_LBUTTONUP` after Windows `WM_LBUTTONDBLCLK`
/// is swallowed (one-shot, Magpie `traydouble.go` pattern).
pub const TRAY_DOUBLE_RELEASE_MS: u64 = 2000;

static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

/// Process-monotonic millisecond clock starting at `1` so `0` cleanly
/// represents "never occurred". Immune to wall-clock/NTP jumps.
pub fn monotonic_now_ms() -> u64 {
    let origin = MONOTONIC_EPOCH.get_or_init(Instant::now);
    origin.elapsed().as_millis() as u64 + 1
}

/// One-shot guard that swallows the trailing `WM_LBUTTONUP` event emitted
/// right after `WM_LBUTTONDBLCLK` on Windows.
#[derive(Debug, Default)]
pub struct TrayDoubleGuard {
    until_ms: AtomicU64,
}

impl TrayDoubleGuard {
    pub const fn new() -> Self {
        Self {
            until_ms: AtomicU64::new(0),
        }
    }

    pub fn mark_doubled(&self, now_ms: u64) {
        self.until_ms.store(
            now_ms.saturating_add(TRAY_DOUBLE_RELEASE_MS),
            Ordering::SeqCst,
        );
    }

    /// Consumes any armed double-click window and returns `true` iff `now_ms`
    /// fell inside it. Always resets so a subsequent real click is never eaten.
    pub fn swallow_trailing_click(&self, now_ms: u64) -> bool {
        let until = self.until_ms.swap(0, Ordering::SeqCst);
        until > 0 && now_ms < until
    }
}

/// Whether `WindowEvent::Focused(false)` should auto-hide the panel.
pub fn should_hide_on_blur(visible: bool, now_ms: u64, last_show_ms: u64, grace_ms: u64) -> bool {
    if !visible {
        return false;
    }
    if last_show_ms > 0 && now_ms.saturating_sub(last_show_ms) < grace_ms {
        return false;
    }
    true
}

/// Delay until the end of the settle-grace window plus a 20ms buffer so a
/// suppressed early blur is always rechecked once grace expires.
pub fn settle_grace_recheck_delay_ms(now_ms: u64, last_show_ms: u64, grace_ms: u64) -> u64 {
    let elapsed = now_ms.saturating_sub(last_show_ms);
    grace_ms.saturating_sub(elapsed).saturating_add(20)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAction {
    Hide,
    Show,
}

pub fn panel_click_action(visible: bool, focused: bool) -> PanelAction {
    if visible && focused {
        PanelAction::Hide
    } else {
        PanelAction::Show
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelClickDecision {
    Show,
    Hide,
    Ignore,
}

/// Time-aware tray left-click state machine.
pub fn decide_panel_click(
    visible: bool,
    focused: bool,
    now_ms: u64,
    last_show_ms: u64,
    last_blur_hide_ms: u64,
) -> PanelClickDecision {
    if visible
        && focused
        && last_show_ms > 0
        && now_ms.saturating_sub(last_show_ms) < DOUBLE_CLICK_GUARD_MS
    {
        return PanelClickDecision::Ignore;
    }
    let recent_blur =
        last_blur_hide_ms > 0 && now_ms.saturating_sub(last_blur_hide_ms) < RETOGGLE_GUARD_MS;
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

/// Physical pixel rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PxRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAnchor {
    /// macOS: menubar at top, hang centered below icon/cursor.
    BelowCursor,
    /// Windows: anchor relative to taskbar edge / work-area corner.
    TaskbarAware,
}

pub const PANEL_ANCHOR: PanelAnchor = if cfg!(target_os = "macos") {
    PanelAnchor::BelowCursor
} else {
    PanelAnchor::TaskbarAware
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarEdge {
    Bottom,
    Top,
    Left,
    Right,
}

/// Infer which edge of `monitor` hosts the OS taskbar from `work` area insets.
pub fn detect_taskbar_edge(monitor: PxRect, work: PxRect) -> TaskbarEdge {
    let top_inset = work.y - monitor.y;
    let left_inset = work.x - monitor.x;
    let right_inset = (monitor.x + monitor.w) - (work.x + work.w);
    let bottom_inset = (monitor.y + monitor.h) - (work.y + work.h);

    if top_inset >= bottom_inset
        && top_inset > left_inset
        && top_inset > right_inset
        && top_inset > 4.0
    {
        TaskbarEdge::Top
    } else if left_inset > right_inset && left_inset > bottom_inset && left_inset > 4.0 {
        TaskbarEdge::Left
    } else if right_inset >= left_inset && right_inset > bottom_inset && right_inset > 4.0 {
        TaskbarEdge::Right
    } else {
        TaskbarEdge::Bottom
    }
}

/// Returns true when the clicked tray icon rect lies inside `work` rather than
/// on the taskbar strip — i.e., Windows 11 `NotifyIconOverflowWindow` flyout.
pub fn icon_in_overflow(icon: Option<PxRect>, _monitor: PxRect, work: PxRect) -> bool {
    let Some(r) = icon else {
        return true;
    };
    if r.w <= 0.0 || r.h <= 0.0 {
        return true;
    }
    let cx = r.x + r.w / 2.0;
    let cy = r.y + r.h / 2.0;
    cx >= work.x && cx < work.x + work.w && cy >= work.y && cy < work.y + work.h
}

pub fn resolve_tray_anchor_px(cursor: (f64, f64), icon_rect: Option<PxRect>) -> (f64, f64) {
    match icon_rect {
        Some(r) if r.w > 0.0 && r.h > 0.0 => (r.x + r.w / 2.0, r.y + r.h),
        _ => cursor,
    }
}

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

/// Geometry for a physical monitor display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorGeometry {
    pub monitor: PxRect,
    pub work: PxRect,
    pub scale: f64,
}

/// Cached monitor entry used to avoid redundant `available_monitors()` calls on
/// every tray open/reposition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CachedMonitor {
    pub geom: MonitorGeometry,
    pub is_primary: bool,
}

const MONITOR_CACHE_TTL_MS: u64 = 5_000;

#[derive(Debug, Default)]
struct MonitorCacheInner {
    updated_ms: u64,
    monitors: Vec<CachedMonitor>,
}

/// Short-TTL cache of monitor geometry so tray clicks don't re-enumerate displays
/// redundantly within a single open or rapid consecutive opens.
#[derive(Debug, Default)]
pub struct MonitorCache {
    inner: std::sync::Mutex<MonitorCacheInner>,
}

impl MonitorCache {
    pub const fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(MonitorCacheInner {
                updated_ms: 0,
                monitors: Vec::new(),
            }),
        }
    }

    pub fn lookup(&self, now_ms: u64, pt: Option<(f64, f64)>) -> Option<MonitorGeometry> {
        let guard = self.inner.lock().ok()?;
        if guard.monitors.is_empty()
            || guard.updated_ms == 0
            || now_ms.saturating_sub(guard.updated_ms) >= MONITOR_CACHE_TTL_MS
        {
            return None;
        }
        if let Some(p) = pt {
            // Only satisfy point lookups from cache if the point actually lies in a cached monitor.
            return guard
                .monitors
                .iter()
                .find(|m| {
                    let r = m.geom.monitor;
                    p.0 >= r.x && p.0 < r.x + r.w && p.1 >= r.y && p.1 < r.y + r.h
                })
                .map(|m| m.geom);
        }
        guard
            .monitors
            .iter()
            .find(|m| m.is_primary)
            .or_else(|| guard.monitors.first())
            .map(|m| m.geom)
    }

    pub fn store(&self, now_ms: u64, monitors: Vec<CachedMonitor>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.updated_ms = now_ms;
            guard.monitors = monitors;
        }
    }

    pub fn invalidate(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.updated_ms = 0;
            guard.monitors.clear();
        }
    }
}

/// Compute top-left physical coordinates for the tray panel inside `geom.work`.
pub fn panel_origin_for_edge(
    anchor_mode: PanelAnchor,
    geom: MonitorGeometry,
    anchor_pt: (f64, f64),
    icon_rect: Option<PxRect>,
    size: (f64, f64),
    gap: f64,
) -> (f64, f64) {
    let MonitorGeometry {
        monitor,
        work,
        scale,
    } = geom;
    let (w, h) = size;
    let min_x = work.x + gap;
    let max_x = (work.x + work.w - w - gap).max(work.x);
    let min_y = work.y + gap;
    let max_y = (work.y + work.h - h - gap).max(work.y);

    match anchor_mode {
        PanelAnchor::BelowCursor => {
            let x = (anchor_pt.0 - w / 2.0).clamp(min_x.min(max_x), max_x);
            let y = (anchor_pt.1 + 6.0 * scale.max(1.0)).clamp(work.y, max_y);
            (x, y)
        }
        PanelAnchor::TaskbarAware => {
            let edge = detect_taskbar_edge(monitor, work);
            let overflow = icon_in_overflow(icon_rect, monitor, work);
            match edge {
                TaskbarEdge::Bottom => {
                    let x = if overflow {
                        max_x
                    } else {
                        (anchor_pt.0 - w / 2.0).clamp(min_x.min(max_x), max_x)
                    };
                    (x, max_y)
                }
                TaskbarEdge::Top => {
                    let x = if overflow {
                        max_x
                    } else {
                        (anchor_pt.0 - w / 2.0).clamp(min_x.min(max_x), max_x)
                    };
                    (x, min_y.min(max_y))
                }
                TaskbarEdge::Left => {
                    let y = if overflow {
                        max_y
                    } else {
                        let ic_cy = icon_rect.map(|r| r.y + r.h / 2.0).unwrap_or(anchor_pt.1);
                        (ic_cy - h / 2.0).clamp(min_y.min(max_y), max_y)
                    };
                    (min_x.min(max_x), y)
                }
                TaskbarEdge::Right => {
                    let y = if overflow {
                        max_y
                    } else {
                        let ic_cy = icon_rect.map(|r| r.y + r.h / 2.0).unwrap_or(anchor_pt.1);
                        (ic_cy - h / 2.0).clamp(min_y.min(max_y), max_y)
                    };
                    (max_x, y)
                }
            }
        }
    }
}

/// Logical point rectangle in AppKit's unified bottom-up screen space
/// (`(x, y)` is bottom-left; `+y` points upward).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppKitRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Logical AppKit screen bounds (`frame` and `visibleFrame`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppKitScreen {
    pub frame: AppKitRect,
    pub visible_frame: AppKitRect,
}

pub fn appkit_rect_contains_point(r: AppKitRect, pt: (f64, f64)) -> bool {
    r.w > 0.0 && r.h > 0.0 && pt.0 >= r.x && pt.0 <= r.x + r.w && pt.1 >= r.y && pt.1 <= r.y + r.h
}

/// Select the AppKit screen containing `pt` in unified logical points, using
/// half-open bounds first so adjacent displays (e.g. `1512` seam) never overlap,
/// then inclusive fallback for far edges, then primary (`screens[0]`).
pub fn appkit_screen_for_point(screens: &[AppKitScreen], pt: (f64, f64)) -> Option<AppKitScreen> {
    screens
        .iter()
        .find(|s| {
            let f = s.frame;
            f.w > 0.0
                && f.h > 0.0
                && pt.0 >= f.x
                && pt.0 < f.x + f.w
                && pt.1 >= f.y
                && pt.1 < f.y + f.h
        })
        .or_else(|| {
            screens
                .iter()
                .find(|s| appkit_rect_contains_point(s.frame, pt))
        })
        .or_else(|| screens.first())
        .copied()
}

/// Compute panel frame in AppKit's unified bottom-up logical point space,
/// centered under `anchor_rect` (or `cursor_pt`) and clamped inside `visible_frame`.
pub fn appkit_panel_frame(
    visible_frame: AppKitRect,
    anchor_rect: Option<AppKitRect>,
    cursor_pt: (f64, f64),
    panel_size: (f64, f64),
    gap_y: f64,
    margin: f64,
) -> AppKitRect {
    let (w, h) = panel_size;
    let (anchor_cx, raw_top) = match anchor_rect {
        Some(ar) if ar.w > 0.0 && ar.h > 0.0 => (ar.x + ar.w / 2.0, ar.y - gap_y),
        _ => (
            cursor_pt.0,
            (cursor_pt.1 - gap_y).min(visible_frame.y + visible_frame.h - gap_y),
        ),
    };
    let min_x = visible_frame.x + margin;
    let max_x = (visible_frame.x + visible_frame.w - w - margin).max(visible_frame.x);
    let x = (anchor_cx - w / 2.0).clamp(min_x.min(max_x), max_x);

    let min_y = visible_frame.y + margin;
    let max_y = (visible_frame.y + visible_frame.h - h).max(visible_frame.y);
    let y = (raw_top - h).clamp(min_y.min(max_y), max_y);

    AppKitRect { x, y, w, h }
}

/// Refit an already-visible macOS tray panel in place in AppKit logical point
/// space, keeping its top edge and horizontal center stable within `visible_frame`.
pub fn appkit_panel_refit_in_place(
    current: AppKitRect,
    visible_frame: AppKitRect,
    new_size: (f64, f64),
    margin: f64,
) -> AppKitRect {
    let (nw, nh) = new_size;
    let min_x = visible_frame.x + margin;
    let max_x = (visible_frame.x + visible_frame.w - nw - margin).max(visible_frame.x);
    let min_y = visible_frame.y + margin;
    let max_y = (visible_frame.y + visible_frame.h - nh).max(visible_frame.y);

    let cx = current.x + current.w / 2.0;
    let x = (cx - nw / 2.0).clamp(min_x.min(max_x), max_x);
    let top = current.y + current.h;
    let y = (top - nh).clamp(min_y.min(max_y), max_y);

    AppKitRect { x, y, w: nw, h: nh }
}

/// Top clearance reserved when anchoring under the cursor in a macOS Fullscreen
/// Space whose `visibleFrame == frame` and whose status-item rect is offscreen.
pub const MACOS_FULLSCREEN_MENUBAR_FALLBACK_PT: f64 = 38.0;

/// Filter out zero-sized or offscreen-above-display status item rects reported
/// while a fullscreen Space's auto-hidden menu bar is retracted or animating.
pub fn sanitize_macos_anchor_rect(
    screen: AppKitScreen,
    anchor: Option<AppKitRect>,
) -> Option<AppKitRect> {
    let ar = anchor?;
    if ar.w > 0.0
        && ar.h > 0.0
        && ar.y + ar.h > screen.frame.y
        && ar.y < screen.frame.y + screen.frame.h - 4.0
    {
        Some(ar)
    } else {
        None
    }
}

/// Effective visible frame for AppKit tray placement/resizing: in a Fullscreen
/// Space (`visibleFrame == frame`, `top_inset < 1pt`), reserve top clearance
/// whenever no on-screen status-item anchor rect was obtained.
pub fn appkit_effective_visible_frame(
    screen: AppKitScreen,
    anchor: Option<AppKitRect>,
) -> AppKitRect {
    let mut vf = screen.visible_frame;
    let top_inset = (screen.frame.y + screen.frame.h) - (vf.y + vf.h);
    if anchor.is_none()
        && top_inset < 1.0
        && vf.h > MACOS_FULLSCREEN_MENUBAR_FALLBACK_PT + PANEL_MIN_H
    {
        vf.h -= MACOS_FULLSCREEN_MENUBAR_FALLBACK_PT;
    }
    vf
}

/// Refit an ALREADY visible panel to `new_size` in place (Magpie `panelrefit.go`),
/// keeping its horizontal center and anchored edge stable so overflow panels
/// never jump when Windows closes the overflow flyout, and bottom-anchored panels
/// grow upward instead of clipping behind the taskbar.
pub fn panel_refit_in_place(
    current: PxRect,
    work: PxRect,
    new_size: (f64, f64),
    anchor_top: bool,
    gap: f64,
) -> (f64, f64) {
    let (nw, nh) = new_size;
    let min_x = work.x + gap;
    let max_x = (work.x + work.w - nw - gap).max(work.x);
    let min_y = work.y + gap;
    let max_y = (work.y + work.h - nh - gap).max(work.y);

    let cx = current.x + current.w / 2.0;
    let x = (cx - nw / 2.0).clamp(min_x.min(max_x), max_x);
    let y = if anchor_top {
        current.y.clamp(work.y, max_y)
    } else {
        let bottom = current.y + current.h;
        (bottom - nh).clamp(min_y.min(max_y), max_y)
    };
    (x, y)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TrayClickAction {
    #[default]
    Panel,
    Window,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ShellPrefs {
    #[serde(default)]
    pub tray_click: TrayClickAction,
}

pub fn load_shell_prefs(path: &Path) -> ShellPrefs {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return ShellPrefs::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_shell_prefs(path: &Path, prefs: ShellPrefs) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let json = serde_json::to_string_pretty(&prefs).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub struct ShellPrefsStore {
    path: PathBuf,
    inner: std::sync::RwLock<ShellPrefs>,
}

impl ShellPrefsStore {
    pub fn load_or_default(path: PathBuf) -> Self {
        let initial = load_shell_prefs(&path);
        Self {
            path,
            inner: std::sync::RwLock::new(initial),
        }
    }

    pub fn get(&self) -> ShellPrefs {
        *self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set(&self, prefs: ShellPrefs) -> std::io::Result<ShellPrefs> {
        save_shell_prefs(&self.path, prefs)?;
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = prefs;
        Ok(prefs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN_MON: PxRect = PxRect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };
    const WIN_WORK: PxRect = PxRect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1032.0,
    };

    #[test]
    fn early_blur_is_ignored_within_grace_window_and_allowed_after() {
        // 79ms Windows live failure & 218ms macOS live failure must NOT hide.
        assert!(!should_hide_on_blur(
            true,
            1079,
            1000,
            WIN_FOCUS_SETTLE_GRACE_MS
        ));
        assert!(!should_hide_on_blur(
            true,
            1218,
            1000,
            MAC_FOCUS_SETTLE_GRACE_MS
        ));
        assert!(!should_hide_on_blur(
            true,
            1449,
            1000,
            MAC_FOCUS_SETTLE_GRACE_MS
        ));
        // Hidden window never triggers hide-on-blur.
        assert!(!should_hide_on_blur(
            false,
            5000,
            1000,
            WIN_FOCUS_SETTLE_GRACE_MS
        ));
        // After grace window elapses, real click-away blur hides cleanly.
        assert!(should_hide_on_blur(
            true,
            1350,
            1000,
            WIN_FOCUS_SETTLE_GRACE_MS
        ));
        assert!(should_hide_on_blur(
            true,
            1450,
            1000,
            MAC_FOCUS_SETTLE_GRACE_MS
        ));
    }

    #[test]
    fn tray_double_guard_swallows_once_within_window_then_resets() {
        let g = TrayDoubleGuard::new();
        assert!(!g.swallow_trailing_click(1000));
        g.mark_doubled(1000);
        // Trailing WM_LBUTTONUP 40ms later is swallowed once.
        assert!(g.swallow_trailing_click(1040));
        // Subsequent real click inside the original 2s window is NOT swallowed.
        assert!(!g.swallow_trailing_click(1100));
        // Expired guard is not swallowed either.
        g.mark_doubled(2000);
        assert!(!g.swallow_trailing_click(2000 + TRAY_DOUBLE_RELEASE_MS));
    }

    #[test]
    fn detect_taskbar_edges() {
        assert_eq!(detect_taskbar_edge(WIN_MON, WIN_WORK), TaskbarEdge::Bottom);
        assert_eq!(
            detect_taskbar_edge(
                WIN_MON,
                PxRect {
                    x: 0.0,
                    y: 48.0,
                    w: 1920.0,
                    h: 1032.0
                }
            ),
            TaskbarEdge::Top
        );
        assert_eq!(
            detect_taskbar_edge(
                WIN_MON,
                PxRect {
                    x: 64.0,
                    y: 0.0,
                    w: 1856.0,
                    h: 1080.0
                }
            ),
            TaskbarEdge::Left
        );
        assert_eq!(
            detect_taskbar_edge(
                WIN_MON,
                PxRect {
                    x: 0.0,
                    y: 0.0,
                    w: 1856.0,
                    h: 1080.0
                }
            ),
            TaskbarEdge::Right
        );
    }

    #[test]
    fn windows_overflow_icon_pins_corner_while_pinned_icon_centers_on_taskbar() {
        // Real overflow click coordinate captured on home-win: (1648, 997) inside work area.
        let overflow_icon = Some(PxRect {
            x: 1632.0,
            y: 981.0,
            w: 32.0,
            h: 32.0,
        });
        assert!(icon_in_overflow(overflow_icon, WIN_MON, WIN_WORK));
        let (x, y) = panel_origin_for_edge(
            PanelAnchor::TaskbarAware,
            MonitorGeometry {
                monitor: WIN_MON,
                work: WIN_WORK,
                scale: 1.0,
            },
            (1648.0, 1013.0),
            overflow_icon,
            (380.0, 468.0),
            12.0,
        );
        assert_eq!((x, y), (1920.0 - 380.0 - 12.0, 1032.0 - 468.0 - 12.0));

        // Direct taskbar icon at x=1500, y=1044..1076 centers horizontally around 1500.
        let bar_icon = Some(PxRect {
            x: 1484.0,
            y: 1044.0,
            w: 32.0,
            h: 32.0,
        });
        assert!(!icon_in_overflow(bar_icon, WIN_MON, WIN_WORK));
        let (x, y) = panel_origin_for_edge(
            PanelAnchor::TaskbarAware,
            MonitorGeometry {
                monitor: WIN_MON,
                work: WIN_WORK,
                scale: 1.0,
            },
            (1500.0, 1076.0),
            bar_icon,
            (380.0, 468.0),
            12.0,
        );
        assert_eq!((x, y), (1500.0 - 190.0, 1032.0 - 468.0 - 12.0));
    }

    #[test]
    fn refit_keeps_bottom_anchored_on_windows_and_top_anchored_on_macos() {
        // Windows bottom taskbar: growing height pushes y UP so bottom stays at 1020.
        let win_curr = PxRect {
            x: 1528.0,
            y: 720.0,
            w: 380.0,
            h: 300.0,
        };
        let (nx, ny) = panel_refit_in_place(win_curr, WIN_WORK, (380.0, 420.0), false, 12.0);
        assert_eq!((nx, ny), (1528.0, 1020.0 - 420.0));

        // macOS menubar: growing height keeps y=50 fixed so panel grows downward.
        let mac_work = PxRect {
            x: 0.0,
            y: 50.0,
            w: 3024.0,
            h: 1914.0,
        };
        let mac_curr = PxRect {
            x: 1120.0,
            y: 62.0,
            w: 760.0,
            h: 600.0,
        };
        let (mx, my) = panel_refit_in_place(mac_curr, mac_work, (760.0, 800.0), true, 12.0);
        assert_eq!((mx, my), (1120.0, 62.0));
    }

    #[test]
    fn macos_panel_clamps_symmetrically_at_left_and_right_edges() {
        let mac_work = PxRect {
            x: 0.0,
            y: 50.0,
            w: 3024.0,
            h: 1914.0,
        };
        let (lx, ly) = panel_origin_for_edge(
            PanelAnchor::BelowCursor,
            MonitorGeometry {
                monitor: PxRect {
                    x: 0.0,
                    y: 0.0,
                    w: 3024.0,
                    h: 1964.0,
                },
                work: mac_work,
                scale: 2.0,
            },
            (20.0, 40.0),
            None,
            (760.0, 936.0),
            24.0,
        );
        assert_eq!((lx, ly), (24.0, 52.0));
    }

    #[test]
    fn decide_panel_click_respects_blur_and_double_click_guards() {
        assert_eq!(
            decide_panel_click(false, false, 10_000, 0, 0),
            PanelClickDecision::Show
        );
        assert_eq!(
            decide_panel_click(true, true, 10_000 + DOUBLE_CLICK_GUARD_MS - 10, 10_000, 0),
            PanelClickDecision::Ignore
        );
        // Unfocused visible panel within DOUBLE_CLICK_GUARD_MS re-shows/focuses unless blurred.
        assert_eq!(
            decide_panel_click(true, false, 10_000 + 80, 10_000, 0),
            PanelClickDecision::Show
        );
        assert_eq!(
            decide_panel_click(true, true, 10_000 + DOUBLE_CLICK_GUARD_MS + 10, 10_000, 0),
            PanelClickDecision::Hide
        );
        assert_eq!(
            decide_panel_click(false, false, 15_080, 10_000, 15_000),
            PanelClickDecision::Ignore
        );
        assert_eq!(
            decide_panel_click(false, false, 15_000 + RETOGGLE_GUARD_MS, 10_000, 15_000),
            PanelClickDecision::Show
        );
    }

    #[test]
    fn shell_prefs_round_trip_and_default_fallback() {
        let dir = std::env::temp_dir().join(format!("tetherly-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("shell-prefs.json");
        assert_eq!(load_shell_prefs(&path), ShellPrefs::default());

        let store = ShellPrefsStore::load_or_default(path.clone());
        let saved = store
            .set(ShellPrefs {
                tray_click: TrayClickAction::Window,
            })
            .expect("save shell prefs");
        assert_eq!(saved.tray_click, TrayClickAction::Window);
        assert_eq!(load_shell_prefs(&path).tray_click, TrayClickAction::Window);

        std::fs::write(&path, "{broken").expect("corrupt write");
        assert_eq!(load_shell_prefs(&path), ShellPrefs::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settle_grace_recheck_delay_includes_buffer() {
        assert_eq!(settle_grace_recheck_delay_ms(1100, 1000, 450), 370);
        assert_eq!(settle_grace_recheck_delay_ms(1450, 1000, 450), 20);
        assert_eq!(settle_grace_recheck_delay_ms(2000, 1000, 450), 20);
    }

    #[test]
    fn monitor_cache_serves_hits_and_expires_after_ttl() {
        let cache = MonitorCache::new();
        assert_eq!(cache.lookup(1000, Some((100.0, 100.0))), None);

        let geom = MonitorGeometry {
            monitor: WIN_MON,
            work: WIN_WORK,
            scale: 1.0,
        };
        cache.store(
            1000,
            vec![CachedMonitor {
                geom,
                is_primary: true,
            }],
        );
        assert_eq!(cache.lookup(1500, Some((100.0, 100.0))), Some(geom));
        assert_eq!(cache.lookup(1500, None), Some(geom));
        assert_eq!(cache.lookup(1500, Some((3000.0, 100.0))), None);
        assert_eq!(
            cache.lookup(1000 + MONITOR_CACHE_TTL_MS, Some((100.0, 100.0))),
            None
        );

        cache.invalidate();
        assert_eq!(cache.lookup(1500, None), None);
    }

    #[test]
    fn appkit_mixed_dpi_primary_and_external_placement_and_refit() {
        // 2x Retina Primary (0, 0, 1512x982) + 1x External (1512, 0, 1920x1080)
        // in AppKit unified bottom-up logical point space.
        let primary = AppKitScreen {
            frame: AppKitRect {
                x: 0.0,
                y: 0.0,
                w: 1512.0,
                h: 982.0,
            },
            visible_frame: AppKitRect {
                x: 0.0,
                y: 70.0, // Dock at bottom
                w: 1512.0,
                h: 880.0, // Top at 950 (32pt menu bar)
            },
        };
        let external = AppKitScreen {
            frame: AppKitRect {
                x: 1512.0,
                y: 0.0,
                w: 1920.0,
                h: 1080.0,
            },
            visible_frame: AppKitRect {
                x: 1512.0,
                y: 0.0,
                w: 1920.0,
                h: 1055.0, // Top at 1055 (25pt menu bar)
            },
        };
        let screens = [primary, external];

        // Seam x = 1512.0 belongs strictly to the external monitor (no overlap).
        assert_eq!(
            appkit_screen_for_point(&screens, (1511.5, 960.0)),
            Some(primary)
        );
        assert_eq!(
            appkit_screen_for_point(&screens, (1512.0, 1060.0)),
            Some(external)
        );

        // Status item near right edge of 1x External display: clamps inside external visibleFrame.
        let ext_status = AppKitRect {
            x: 3400.0,
            y: 1055.0,
            w: 28.0,
            h: 25.0,
        };
        let placed_ext = appkit_panel_frame(
            external.visible_frame,
            Some(ext_status),
            (3414.0, 1067.0),
            (PANEL_W, PANEL_H),
            6.0,
            PANEL_GAP,
        );
        assert_eq!(
            placed_ext,
            AppKitRect {
                x: 1512.0 + 1920.0 - PANEL_W - PANEL_GAP, // 3040.0
                y: 1055.0 - 6.0 - PANEL_H,                // 581.0
                w: PANEL_W,
                h: PANEL_H,
            }
        );

        // Status item near left edge of External display must NOT bleed onto Primary (< 1512).
        let ext_left_status = AppKitRect {
            x: 1520.0,
            y: 1055.0,
            w: 28.0,
            h: 25.0,
        };
        let placed_ext_left = appkit_panel_frame(
            external.visible_frame,
            Some(ext_left_status),
            (1534.0, 1067.0),
            (PANEL_W, PANEL_H),
            6.0,
            PANEL_GAP,
        );
        assert_eq!(placed_ext_left.x, 1512.0 + PANEL_GAP);

        // In-place resize refit on External keeps top edge (1049.0) fixed and grows/shrinks downward.
        let refit_shorter = appkit_panel_refit_in_place(
            placed_ext,
            external.visible_frame,
            (PANEL_W, 300.0),
            PANEL_GAP,
        );
        assert_eq!(
            refit_shorter,
            AppKitRect {
                x: placed_ext.x,
                y: 1049.0 - 300.0,
                w: PANEL_W,
                h: 300.0,
            }
        );

        // Placement on 2x Primary respects Dock bottom inset (y >= 70 + 12) and top menubar.
        let pri_status = AppKitRect {
            x: 1200.0,
            y: 950.0,
            w: 28.0,
            h: 32.0,
        };
        let placed_pri = appkit_panel_frame(
            primary.visible_frame,
            Some(pri_status),
            (1214.0, 966.0),
            (PANEL_W, PANEL_H),
            6.0,
            PANEL_GAP,
        );
        assert_eq!(
            placed_pri,
            AppKitRect {
                x: 1214.0 - PANEL_W / 2.0,
                y: 950.0 - 6.0 - PANEL_H,
                w: PANEL_W,
                h: PANEL_H,
            }
        );
    }

    #[test]
    fn appkit_fullscreen_space_sanitizes_anchor_and_reserves_menubar_inset() {
        let fullscreen = AppKitScreen {
            frame: AppKitRect {
                x: 0.0,
                y: 0.0,
                w: 1470.0,
                h: 956.0,
            },
            visible_frame: AppKitRect {
                x: 0.0,
                y: 0.0,
                w: 1470.0,
                h: 956.0,
            },
        };

        // Revealed fullscreen menubar status item stays anchored cleanly 6pt below the bar.
        let revealed_status = AppKitRect {
            x: 960.0,
            y: 923.0,
            w: 28.0,
            h: 33.0,
        };
        let valid_anchor = sanitize_macos_anchor_rect(fullscreen, Some(revealed_status));
        assert_eq!(valid_anchor, Some(revealed_status));
        let vf_with_anchor = appkit_effective_visible_frame(fullscreen, valid_anchor);
        assert_eq!(vf_with_anchor, fullscreen.visible_frame);
        let placed_anchored = appkit_panel_frame(
            vf_with_anchor,
            valid_anchor,
            (974.0, 940.0),
            (PANEL_W, PANEL_H),
            6.0,
            PANEL_GAP,
        );
        assert_eq!(placed_anchored.y + placed_anchored.h, 917.0);

        // Retracted/offscreen menubar status item is filtered out and fallback clearance applies.
        let offscreen_status = AppKitRect {
            x: 960.0,
            y: 956.0,
            w: 28.0,
            h: 33.0,
        };
        let sanitized_none = sanitize_macos_anchor_rect(fullscreen, Some(offscreen_status));
        assert_eq!(sanitized_none, None);
        let vf_fallback = appkit_effective_visible_frame(fullscreen, sanitized_none);
        assert_eq!(vf_fallback.h, 956.0 - MACOS_FULLSCREEN_MENUBAR_FALLBACK_PT);
        let placed_fallback = appkit_panel_frame(
            vf_fallback,
            sanitized_none,
            (974.0, 954.0),
            (PANEL_W, PANEL_H),
            6.0,
            PANEL_GAP,
        );
        assert!(
            placed_fallback.y + placed_fallback.h <= 956.0 - MACOS_FULLSCREEN_MENUBAR_FALLBACK_PT
        );

        // Normal Desktop screen with existing menubar top inset leaves visible_frame untouched.
        let desktop = AppKitScreen {
            frame: AppKitRect {
                x: 0.0,
                y: 0.0,
                w: 1512.0,
                h: 982.0,
            },
            visible_frame: AppKitRect {
                x: 0.0,
                y: 70.0,
                w: 1512.0,
                h: 880.0,
            },
        };
        assert_eq!(
            appkit_effective_visible_frame(desktop, None),
            desktop.visible_frame
        );
    }
}
