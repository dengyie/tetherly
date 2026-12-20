// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Floating phone mirror window (`phone-mirror`): scrcpy-style frameless
//! always-on-top secondary WebView window management and geometry helpers.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use tauri::{Emitter, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

pub const MIRROR_LABEL: &str = "phone-mirror";
const DEFAULT_CHROME_HEIGHT_PX: f64 = 76.0;
const MIRROR_PEER_CHANNEL: &str = "tetherly://mirror-peer";

static OPEN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static MIRROR_LOADED: AtomicBool = AtomicBool::new(false);
static PENDING_MIRROR_PEER: Mutex<Option<MirrorPeerPayload>> = Mutex::new(None);
/// True when the phone-mirror UI already initiated shutdown (`close_phone_mirror`),
/// so OS-triggered close/destroy does not race or double-stop the session.
static MIRROR_STOPPED_BY_UI: AtomicBool = AtomicBool::new(false);
static MIRROR_PEER_ID: Mutex<String> = Mutex::new(String::new());

/// Reset close guard for a newly opened or re-shown phone-mirror target peer.
pub fn reset_mirror_close_guard(peer_id: &str) {
    reset_mirror_close_guard_in(&MIRROR_STOPPED_BY_UI, &MIRROR_PEER_ID, peer_id);
}

fn reset_mirror_close_guard_in(
    stopped_flag: &AtomicBool,
    peer_cell: &Mutex<String>,
    peer_id: &str,
) {
    stopped_flag.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = peer_cell.lock() {
        *guard = peer_id.trim().to_string();
    }
}

/// Mark that UI teardown explicitly stopped/closed the phone-mirror window.
pub fn mark_mirror_stopped_by_ui() {
    MIRROR_STOPPED_BY_UI.store(true, Ordering::SeqCst);
}

/// Atomically consume an unstopped close event; returns `Some(peer_id)` at most
/// once per open/show lifecycle if UI has not already closed the mirror.
pub fn take_unstopped_mirror_peer() -> Option<String> {
    take_unstopped_mirror_peer_in(&MIRROR_STOPPED_BY_UI, &MIRROR_PEER_ID)
}

fn take_unstopped_mirror_peer_in(
    stopped_flag: &AtomicBool,
    peer_cell: &Mutex<String>,
) -> Option<String> {
    if stopped_flag.swap(true, Ordering::SeqCst) {
        return None;
    }
    Some(
        peer_cell
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default(),
    )
}

/// Decide whether OS close/destroy of `phone-mirror` should stop the daemon's
/// active remote session without tearing down unrelated AirPlay/desktop sessions.
pub fn should_stop_session_for_mirror_close(
    mirror_peer: &str,
    session: &serde_json::Value,
) -> bool {
    if session.get("active").and_then(|v| v.as_bool()) != Some(true) {
        return false;
    }
    let active_peer = session
        .get("peer_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let mirror_peer = mirror_peer.trim();
    // AirPlay sessions share the daemon's uxplay receiver lifecycle; closing the
    // floating mirror window must not stop the receiver via stop_session.
    if active_peer == "airplay" || mirror_peer == "airplay" {
        return false;
    }
    if !mirror_peer.is_empty() {
        return active_peer == mirror_peer;
    }
    let platform = session
        .get("peer_platform")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let direction = session
        .get("direction")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    matches!(platform, "android" | "ios") || matches!(direction, "push_mirror" | "pull_mirror")
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MirrorPeerPayload {
    pub peer_id: String,
    pub peer_name: Option<String>,
    pub auto_attach: bool,
}

fn reset_mirror_loaded_in(loaded: &AtomicBool, pending: &Mutex<Option<MirrorPeerPayload>>) {
    let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
    loaded.store(false, Ordering::SeqCst);
    *slot = None;
}

/// Reset phone mirror WebView load state (on fresh spawn or window destruction).
pub fn reset_mirror_loaded() {
    reset_mirror_loaded_in(&MIRROR_LOADED, &PENDING_MIRROR_PEER);
}

fn deliver_or_queue_mirror_peer_in(
    loaded: &AtomicBool,
    pending: &Mutex<Option<MirrorPeerPayload>>,
    payload: MirrorPeerPayload,
) -> Option<MirrorPeerPayload> {
    let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
    if loaded.load(Ordering::SeqCst) {
        Some(payload)
    } else {
        *slot = Some(payload);
        None
    }
}

fn take_pending_mirror_peer_in(
    loaded: &AtomicBool,
    pending: &Mutex<Option<MirrorPeerPayload>>,
) -> Option<MirrorPeerPayload> {
    let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
    loaded.store(true, Ordering::SeqCst);
    slot.take()
}

/// Atomically mark `"phone-mirror"` loaded and drain any peer-switch payload
/// queued before the WebView listener attached.
#[tauri::command]
pub fn take_pending_mirror_peer() -> Option<MirrorPeerPayload> {
    take_pending_mirror_peer_in(&MIRROR_LOADED, &PENDING_MIRROR_PEER)
}

/// Compute the initial logical `(width, height)` for the floating phone mirror
/// window given source video dimensions and top/bottom chrome height.
pub fn compute_mirror_window_size(src_w: u32, src_h: u32, chrome_h: f64) -> (f64, f64) {
    let chrome = if chrome_h.is_finite() {
        chrome_h.max(0.0)
    } else {
        0.0
    };
    if src_w == 0 || src_h == 0 {
        return (360.0, 740.0 + chrome);
    }

    let wf = f64::from(src_w);
    let hf = f64::from(src_h);
    if src_h >= src_w {
        let raw_w = 720.0 * (wf / hf);
        let w = raw_w.clamp(260.0, 520.0);
        let content_h = (w * (hf / wf)).clamp(320.0, 820.0);
        (w.round(), (content_h + chrome).round())
    } else {
        let init_w = 780.0_f64.clamp(420.0, 960.0);
        let content_h = (init_w * (hf / wf)).clamp(240.0, 620.0);
        let w = (content_h * (wf / hf)).clamp(420.0, 960.0);
        (w.round(), (content_h + chrome).round())
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Build the SPA hash route for opening the phone mirror window directly on
/// a target peer.
pub fn build_mirror_hash(peer_id: &str, peer_name: Option<&str>, auto_attach: bool) -> String {
    let attach = if auto_attach { "1" } else { "0" };
    format!(
        "#phone-mirror&peer={}&name={}&attach={attach}",
        percent_encode(peer_id),
        percent_encode(peer_name.unwrap_or_default()),
    )
}

/// Physical pixel rectangle for monitor bounds clamping.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Compute the new top-left physical position when resizing a window to
/// logical `(target_w, target_h)` at `scale` while keeping its center anchored
/// and clamping directly against monitor physical bounds (only clamping `>= 0`
/// when no monitor is returned).
#[cfg(any(windows, test))]
pub fn centered_resize_origin_px(
    old_pos_px: (i32, i32),
    old_size_px: (u32, u32),
    target_logical_size: (f64, f64),
    scale: f64,
    monitor_bounds_px: Option<PhysicalBounds>,
) -> (i32, i32) {
    let scale = if scale.is_finite() {
        scale.max(0.5)
    } else {
        1.0
    };
    let target_w_px = target_logical_size.0 * scale;
    let target_h_px = target_logical_size.1 * scale;
    let center_x = f64::from(old_pos_px.0) + f64::from(old_size_px.0) * 0.5;
    let center_y = f64::from(old_pos_px.1) + f64::from(old_size_px.1) * 0.5;
    let raw_x = center_x - target_w_px * 0.5;
    let raw_y = center_y - target_h_px * 0.5;
    let (clamped_x, clamped_y) = match monitor_bounds_px {
        Some(mon) => {
            let mx = f64::from(mon.x);
            let my = f64::from(mon.y);
            let mw = f64::from(mon.width).max(target_w_px);
            let mh = f64::from(mon.height).max(target_h_px);
            (
                raw_x.clamp(mx, (mx + mw - target_w_px).max(mx)),
                raw_y.clamp(my, (my + mh - target_h_px).max(my)),
            )
        }
        None => (raw_x.max(0.0), raw_y.max(0.0)),
    };
    (clamped_x.round() as i32, clamped_y.round() as i32)
}

/// Clamp requested logical `(width, height)` against both hard window limits
/// `(240..=1600, 260..=1200)` and the current monitor's logical bounds so
/// multi-monitor DPI mixes never push the floating window off-screen.
pub fn clamp_logical_size_to_monitor(
    width: f64,
    height: f64,
    monitor_size_px: Option<(u32, u32)>,
    scale: f64,
) -> (f64, f64) {
    let safe_scale = if scale.is_finite() {
        scale.max(0.5)
    } else {
        1.0
    };
    let (mon_max_w, mon_max_h) = match monitor_size_px {
        Some((mw, mh)) if mw > 0 && mh > 0 => (
            ((f64::from(mw) / safe_scale) * 0.96).clamp(240.0, 1600.0),
            ((f64::from(mh) / safe_scale) * 0.94).clamp(260.0, 1200.0),
        ),
        _ => (1600.0, 1200.0),
    };
    (
        width.clamp(240.0, mon_max_w),
        height.clamp(260.0, mon_max_h),
    )
}

fn resize_keeping_center<R: Runtime>(
    w: &tauri::WebviewWindow<R>,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let mon = w
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| w.primary_monitor().ok().flatten());
    let scale = w
        .scale_factor()
        .ok()
        .or_else(|| mon.as_ref().map(|m| m.scale_factor()))
        .unwrap_or(1.0)
        .max(0.5);
    let monitor_px = mon.as_ref().map(|m| {
        let ms = m.size();
        (ms.width, ms.height)
    });
    let (w_clamped, h_clamped) = clamp_logical_size_to_monitor(width, height, monitor_px, scale);

    #[cfg(windows)]
    {
        let pos_opt = if let (Ok(pos), Ok(size)) = (w.outer_position(), w.inner_size()) {
            let bounds = mon.as_ref().map(|m| {
                let mp = m.position();
                let ms = m.size();
                PhysicalBounds {
                    x: mp.x,
                    y: mp.y,
                    width: ms.width,
                    height: ms.height,
                }
            });
            Some(centered_resize_origin_px(
                (pos.x, pos.y),
                (size.width, size.height),
                (w_clamped, h_clamped),
                scale,
                bounds,
            ))
        } else {
            None
        };

        if let Ok(raw) = w.hwnd() {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
            };
            let hwnd = HWND(raw.0);
            let phys_w = (w_clamped * scale).round().clamp(1.0, 16384.0) as i32;
            let phys_h = (h_clamped * scale).round().clamp(1.0, 16384.0) as i32;
            let (x, y, flags) = match pos_opt {
                Some((px, py)) => (px, py, SWP_NOZORDER | SWP_NOACTIVATE),
                None => (0, 0, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE),
            };
            if unsafe { SetWindowPos(hwnd, None, x, y, phys_w, phys_h, flags) }.is_ok() {
                return Ok(());
            }
        }

        if let Some((new_x, new_y)) = pos_opt {
            let _ = w.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(
                new_x, new_y,
            )));
        }
        w.set_size(tauri::Size::Logical(tauri::LogicalSize::new(
            w_clamped, h_clamped,
        )))
        .map_err(|e| e.to_string())
    }

    #[cfg(not(windows))]
    {
        w.set_size(tauri::Size::Logical(tauri::LogicalSize::new(
            w_clamped, h_clamped,
        )))
        .map_err(|e| e.to_string())
    }
}

fn build_mirror_window(
    app: &tauri::AppHandle,
    hash: String,
    title: &str,
    win_w: f64,
    win_h: f64,
) -> Result<(), String> {
    let builder = WebviewWindowBuilder::new(app, MIRROR_LABEL, WebviewUrl::App(hash.into()))
        .title(title)
        .inner_size(win_w, win_h)
        .min_inner_size(240.0, 260.0)
        .max_inner_size(1600.0, 1200.0)
        .resizable(true)
        .always_on_top(true)
        .decorations(false)
        // macOS only (wry ignores it elsewhere): the always-on-top mirror is
        // usually clicked while another app is key, so let that first click
        // reach the phone/nav bar instead of being eaten by window activation.
        .accept_first_mouse(true)
        .visible(true);

    #[cfg(windows)]
    let builder = builder
        .additional_browser_args(crate::traywin::WINDOWS_WEBVIEW_ARGS)
        .background_color(crate::traywin::initial_window_bg());

    let w = builder.build().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    crate::traywin::install_webview2_recovery(app, &w);
    let _ = w.set_focus();
    Ok(())
}

/// Open (or focus and switch peer on) the floating scrcpy-style phone mirror
/// window.
#[tauri::command]
pub async fn open_phone_mirror(
    app: tauri::AppHandle,
    peer_id: String,
    peer_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    auto_attach: Option<bool>,
) -> Result<(), String> {
    let peer_id = peer_id.trim().to_string();
    if peer_id.is_empty() {
        return Err("peer_id is required".to_string());
    }

    let clean_name = peer_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let attach = auto_attach.unwrap_or(false);
    let src_w = width.unwrap_or(0);
    let src_h = height.unwrap_or(0);
    let (raw_w, raw_h) = compute_mirror_window_size(src_w, src_h, DEFAULT_CHROME_HEIGHT_PX);
    let (win_w, win_h) = match app.primary_monitor().ok().flatten() {
        Some(mon) => {
            let ms = mon.size();
            clamp_logical_size_to_monitor(
                raw_w,
                raw_h,
                Some((ms.width, ms.height)),
                mon.scale_factor(),
            )
        }
        None => clamp_logical_size_to_monitor(raw_w, raw_h, None, 1.0),
    };
    let title = match clean_name.as_deref() {
        Some(n) => format!("{n} · Tetherly"),
        None => "Phone Mirror · Tetherly".to_string(),
    };

    let _guard = OPEN_LOCK.lock().await;
    reset_mirror_close_guard(&peer_id);
    if let Some(existing) = app.get_webview_window(MIRROR_LABEL) {
        let _ = existing.unminimize();
        let _ = existing.show();
        let _ = existing.set_title(&title);
        if src_w > 0 && src_h > 0 {
            let _ = resize_keeping_center(&existing, win_w, win_h);
        }
        let _ = existing.set_focus();
        let payload = MirrorPeerPayload {
            peer_id,
            peer_name: clean_name,
            auto_attach: attach,
        };
        if let Some(emit_payload) =
            deliver_or_queue_mirror_peer_in(&MIRROR_LOADED, &PENDING_MIRROR_PEER, payload)
        {
            let _ = app.emit_to(MIRROR_LABEL, MIRROR_PEER_CHANNEL, emit_payload);
        }
        return Ok(());
    }

    reset_mirror_loaded();
    let hash = build_mirror_hash(&peer_id, clean_name.as_deref(), attach);
    let app_handle = app.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tauri::async_runtime::spawn(async move {
        let res = build_mirror_window(&app_handle, hash, &title, win_w, win_h);
        let _ = tx.send(res);
    });
    rx.await.map_err(|e| e.to_string())?
}

/// Resize the floating phone mirror window while keeping its logical center
/// anchored and clamping to the active monitor bounds.
#[tauri::command]
pub fn resize_phone_mirror(app: tauri::AppHandle, width: f64, height: f64) -> Result<(), String> {
    if !width.is_finite() || !height.is_finite() {
        return Err("width and height must be finite numbers".to_string());
    }
    let Some(win) = app.get_webview_window(MIRROR_LABEL) else {
        return Ok(());
    };
    resize_keeping_center(&win, width, height)
}

/// Toggle whether the floating phone mirror window stays above other windows.
#[tauri::command]
pub fn set_phone_mirror_always_on_top(
    app: tauri::AppHandle,
    always_on_top: bool,
) -> Result<(), String> {
    let Some(win) = app.get_webview_window(MIRROR_LABEL) else {
        return Ok(());
    };
    win.set_always_on_top(always_on_top)
        .map_err(|e| e.to_string())
}

/// Close the floating phone mirror window if it is open.
#[tauri::command]
pub fn close_phone_mirror(app: tauri::AppHandle) -> Result<(), String> {
    mark_mirror_stopped_by_ui();
    let Some(win) = app.get_webview_window(MIRROR_LABEL) else {
        return Ok(());
    };
    win.close().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_size_handles_zero_and_default() {
        assert_eq!(compute_mirror_window_size(0, 0, 84.0), (360.0, 824.0));
        assert_eq!(compute_mirror_window_size(0, 1920, 84.0), (360.0, 824.0));
        assert_eq!(compute_mirror_window_size(1080, 0, -20.0), (360.0, 740.0));
        assert_eq!(
            compute_mirror_window_size(0, 0, DEFAULT_CHROME_HEIGHT_PX),
            (360.0, 816.0)
        );
        assert_eq!(
            compute_mirror_window_size(1080, 2400, DEFAULT_CHROME_HEIGHT_PX),
            (324.0, 796.0)
        );
    }

    #[test]
    fn clamp_logical_size_respects_monitor_bounds() {
        // 1366x768 @ 1x caps height below 722 and preserves >=240x260 lower floor.
        let (w, h) = clamp_logical_size_to_monitor(1000.0, 950.0, Some((1366, 768)), 1.0);
        assert!((w - 1000.0).abs() < 0.01);
        assert!((h - 768.0 * 0.94).abs() < 0.01);
        assert_eq!(
            clamp_logical_size_to_monitor(100.0, 100.0, Some((1366, 768)), 1.0),
            (240.0, 260.0)
        );
        // 3840x2160 @ 2x -> 1920x1080 logical -> capped at global 1600x1015.2
        let (w4k, h4k) = clamp_logical_size_to_monitor(2000.0, 1200.0, Some((3840, 2160)), 2.0);
        assert!((w4k - 1600.0).abs() < 0.01);
        assert!((h4k - 1080.0 * 0.94).abs() < 0.01);
    }

    #[test]
    fn compute_size_handles_portrait_and_landscape() {
        // 1080x2400 -> 720 * 1080 / 2400 = 324; content_h = 720; +84 = 804
        assert_eq!(compute_mirror_window_size(1080, 2400, 84.0), (324.0, 804.0));
        // 2400x1080 -> w = 780; content_h = 780 * 1080 / 2400 = 351; +84 = 435
        assert_eq!(compute_mirror_window_size(2400, 1080, 84.0), (780.0, 435.0));
    }

    #[test]
    fn compute_size_clamps_extreme_aspects() {
        // Ultra-tall portrait clamps width to 260 and content height to 820
        assert_eq!(compute_mirror_window_size(100, 2000, 84.0), (260.0, 904.0));
        // Ultra-wide landscape clamps content height to 240 and width to 960
        assert_eq!(compute_mirror_window_size(4000, 400, 84.0), (960.0, 324.0));
        // Square (treated as portrait branch since src_h >= src_w) clamps w to 520
        assert_eq!(compute_mirror_window_size(1000, 1000, 84.0), (520.0, 604.0));
    }

    #[test]
    fn build_mirror_hash_encodes_utf8_and_attach_flag() {
        assert_eq!(
            build_mirror_hash("peer-1_a.b~", Some("小明 Phone & Pro"), true),
            "#phone-mirror&peer=peer-1_a.b~&name=%E5%B0%8F%E6%98%8E%20Phone%20%26%20Pro&attach=1"
        );
        assert_eq!(
            build_mirror_hash("id/1", None, false),
            "#phone-mirror&peer=id%2F1&name=&attach=0"
        );
    }

    #[test]
    fn centered_resize_preserves_negative_top_monitor_coordinates() {
        let top_monitor = Some(PhysicalBounds {
            x: 0,
            y: -1080,
            width: 1920,
            height: 1080,
        });
        // Centered on top monitor: (500, -900) 360x700 -> center (680, -550) -> 400x800 => (480, -950)
        assert_eq!(
            centered_resize_origin_px((500, -900), (360, 700), (400.0, 800.0), 1.0, top_monitor),
            (480, -950)
        );
        // Near top edge of negative-origin monitor clamps to -1080 (not 0).
        assert_eq!(
            centered_resize_origin_px((500, -1070), (360, 400), (400.0, 800.0), 1.0, top_monitor),
            (480, -1080)
        );
        // Near bottom edge of top monitor clamps so bottom stays <= 0.
        assert_eq!(
            centered_resize_origin_px((500, -480), (360, 400), (400.0, 800.0), 1.0, top_monitor),
            (480, -800)
        );
    }

    #[test]
    fn centered_resize_handles_mixed_dpi_and_missing_monitor_fallback() {
        // 2x HiDPI monitor positioned above a 1x primary monitor.
        let hidpi_top = Some(PhysicalBounds {
            x: 0,
            y: -2160,
            width: 3840,
            height: 2160,
        });
        // Window (1000, -1500), size (720, 1480) px -> center (1360, -760); resize 400x500 logical @ 2.0 => 800x1000 px
        assert_eq!(
            centered_resize_origin_px((1000, -1500), (720, 1480), (400.0, 500.0), 2.0, hidpi_top),
            (960, -1260)
        );

        // Fractional 1.5x scaling on primary monitor.
        let scaled_mon = Some(PhysicalBounds {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        });
        // Window (300, 200), size (540, 1110) px -> center (570, 755); resize 400x600 logical @ 1.5 => 600x900 px
        assert_eq!(
            centered_resize_origin_px((300, 200), (540, 1110), (400.0, 600.0), 1.5, scaled_mon),
            (270, 305)
        );

        // No monitor bounds returned -> clamps >= 0.
        assert_eq!(
            centered_resize_origin_px((20, 10), (200, 200), (400.0, 400.0), 1.0, None),
            (0, 0)
        );
    }

    #[test]
    fn pending_mirror_peer_queues_until_loaded_then_emits_without_double_delivery() {
        let loaded = AtomicBool::new(false);
        let pending = Mutex::new(None);
        let p1 = MirrorPeerPayload {
            peer_id: "peer-1".into(),
            peer_name: Some("Phone 1".into()),
            auto_attach: false,
        };
        let p2 = MirrorPeerPayload {
            peer_id: "peer-2".into(),
            peer_name: Some("Phone 2".into()),
            auto_attach: true,
        };

        // Before PhoneMirror attaches listeners, open_phone_mirror queues instead of emitting.
        assert_eq!(deliver_or_queue_mirror_peer_in(&loaded, &pending, p1), None);
        assert_eq!(
            deliver_or_queue_mirror_peer_in(&loaded, &pending, p2.clone()),
            None
        );
        assert!(!loaded.load(Ordering::SeqCst));

        // Mount invokes take_pending_mirror_peer: marks loaded and drains latest queued peer once.
        assert_eq!(take_pending_mirror_peer_in(&loaded, &pending), Some(p2));
        assert!(loaded.load(Ordering::SeqCst));
        assert_eq!(take_pending_mirror_peer_in(&loaded, &pending), None);

        // Once loaded, subsequent switches return Some(payload) for immediate emit and do not queue.
        let p3 = MirrorPeerPayload {
            peer_id: "peer-3".into(),
            peer_name: None,
            auto_attach: false,
        };
        assert_eq!(
            deliver_or_queue_mirror_peer_in(&loaded, &pending, p3.clone()),
            Some(p3)
        );
        assert_eq!(take_pending_mirror_peer_in(&loaded, &pending), None);

        // Window destruction / fresh spawn resets loaded=false and clears any pending payload.
        reset_mirror_loaded_in(&loaded, &pending);
        assert!(!loaded.load(Ordering::SeqCst));
        assert_eq!(
            deliver_or_queue_mirror_peer_in(
                &loaded,
                &pending,
                MirrorPeerPayload {
                    peer_id: "peer-4".into(),
                    peer_name: None,
                    auto_attach: true,
                }
            ),
            None
        );
        reset_mirror_loaded_in(&loaded, &pending);
        assert_eq!(take_pending_mirror_peer_in(&loaded, &pending), None);
    }

    #[test]
    fn mirror_close_guard_prevents_double_stop_and_spares_unrelated_sessions() {
        let stopped = AtomicBool::new(false);
        let peer_cell = Mutex::new(String::new());

        reset_mirror_close_guard_in(&stopped, &peer_cell, "android-1");
        assert_eq!(
            take_unstopped_mirror_peer_in(&stopped, &peer_cell),
            Some("android-1".to_string())
        );
        // Second event (e.g. Destroyed right after CloseRequested) must be a no-op.
        assert_eq!(take_unstopped_mirror_peer_in(&stopped, &peer_cell), None);

        // Re-opening resets the guard; UI-initiated close suppresses OS-close stop.
        reset_mirror_close_guard_in(&stopped, &peer_cell, "android-2");
        stopped.store(true, Ordering::SeqCst);
        assert_eq!(take_unstopped_mirror_peer_in(&stopped, &peer_cell), None);

        // Stops active matching phone session, never unrelated AirPlay or desktop sessions.
        assert!(should_stop_session_for_mirror_close(
            "android-1",
            &serde_json::json!({ "active": true, "peer_id": "android-1", "peer_platform": "android" })
        ));
        assert!(!should_stop_session_for_mirror_close(
            "android-1",
            &serde_json::json!({ "active": true, "peer_id": "airplay", "peer_platform": "ios" })
        ));
        assert!(!should_stop_session_for_mirror_close(
            "android-1",
            &serde_json::json!({ "active": true, "peer_id": "desktop-1", "peer_platform": "windows" })
        ));
        assert!(!should_stop_session_for_mirror_close(
            "android-1",
            &serde_json::json!({ "active": false, "peer_id": "android-1" })
        ));
        assert!(!should_stop_session_for_mirror_close(
            "airplay",
            &serde_json::json!({ "active": true, "peer_id": "airplay", "peer_platform": "ios" })
        ));
        assert!(!should_stop_session_for_mirror_close(
            "",
            &serde_json::json!({ "active": true, "peer_id": "airplay", "peer_platform": "ios" })
        ));
        assert!(!should_stop_session_for_mirror_close(
            "",
            &serde_json::json!({ "active": true, "peer_id": "desktop-1", "peer_platform": "windows" })
        ));
        assert!(should_stop_session_for_mirror_close(
            "",
            &serde_json::json!({ "active": true, "peer_id": "android-1", "peer_platform": "android" })
        ));
    }
}
