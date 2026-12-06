// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Windows-native WebView2 & Win32 helpers ported from Magpie (`webview2.go`,
//! `memtarget_windows.go`, `webviewmend_windows.go`, `lightweight_rule.go`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Manager, Runtime};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2ProcessFailedEventArgs, ICoreWebView2_19,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC,
    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
};
use webview2_com::ProcessFailedEventHandler;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GetForegroundWindow, GetWindowLongPtrW, IsChild, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ASFW_ANY, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_SYSMENU,
};
use windows_core::{w, Interface, PCWSTR};

use crate::traystate::monotonic_now_ms;

/// Disable Chromium native window occlusion calculation so hidden/locked
/// windows never get wedged with blank white surfaces (Magpie `webview2.go`).
pub const WINDOWS_WEBVIEW_ARGS: &str = "--disable-features=CalculateNativeWinOcclusion";

const MEND_COOLDOWN_MS: u64 = 30_000;

/// Reads `HKCU\...\Personalize\AppsUseLightTheme` (`0` = dark mode, fallback dark).
pub fn is_apps_dark_mode() -> bool {
    const SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    const VALUE: PCWSTR = w!("AppsUseLightTheme");
    let mut key = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, SUBKEY, Some(0), KEY_READ, &mut key) };
    if rc.is_err() {
        return true;
    }
    let mut kind = REG_VALUE_TYPE::default();
    let mut data: u32 = 0;
    let mut len: u32 = std::mem::size_of::<u32>() as u32;
    let q = unsafe {
        RegQueryValueExW(
            key,
            VALUE,
            None,
            Some(&mut kind),
            Some((&mut data as *mut u32).cast()),
            Some(&mut len),
        )
    };
    let _ = unsafe { RegCloseKey(key) };
    if q.is_err() || kind != REG_DWORD {
        return true;
    }
    data == 0
}

/// Pre-seed window background color matching `app.css` `--bg` to avoid white flash.
pub fn initial_window_bg() -> tauri::window::Color {
    if is_apps_dark_mode() {
        tauri::window::Color(26, 26, 28, 255)
    } else {
        tauri::window::Color(244, 244, 246, 255)
    }
}

/// Apply rounded corners, dark-mode DWM title hint, `WS_EX_TOOLWINDOW` (never
/// `WS_EX_NOACTIVATE`), and strip `WS_SYSMENU` so frameless DWM doesn't bleed
/// a close button (Magpie #238).
pub fn configure_windows_tray_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>) {
    let Ok(raw) = panel.hwnd() else {
        return;
    };
    let hwnd = HWND(raw.0);
    let dark: i32 = i32::from(is_apps_dark_mode());
    let round = DWMWCP_ROUND.0 as u32;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&round as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let new_style = style & !(WS_SYSMENU.0 as isize);
        if new_style != style {
            SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_ex = (ex_style | (WS_EX_TOOLWINDOW.0 as isize)) & !(WS_EX_NOACTIVATE.0 as isize);
        if new_ex != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Sync WebView2 `IsVisible` and `MemoryUsageTargetLevel` (`NORMAL` when
/// visible, `LOW` when hidden — Magpie `memtarget_windows.go`).
pub fn set_webview2_state<R: Runtime>(win: &tauri::WebviewWindow<R>, visible: bool) {
    let _ = win.with_webview(move |wv| {
        let ctrl = wv.controller();
        unsafe {
            if visible {
                if let Ok(core) = ctrl.CoreWebView2() {
                    if let Ok(wv19) = core.cast::<ICoreWebView2_19>() {
                        let _ = wv19.SetMemoryUsageTargetLevel(
                            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
                        );
                    }
                }
                let _ = ctrl.SetIsVisible(true);
                let _ = ctrl.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            } else {
                let _ = ctrl.SetIsVisible(false);
                if let Ok(core) = ctrl.CoreWebView2() {
                    if let Ok(wv19) = core.cast::<ICoreWebView2_19>() {
                        let _ = wv19
                            .SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
                    }
                }
            }
        }
    });
}

/// Register WebView2 `ProcessFailed` self-healing (Magpie `webviewmend_windows.go`).
pub fn install_webview2_recovery<R: Runtime>(app: &AppHandle<R>, win: &tauri::WebviewWindow<R>) {
    let label = win.label().to_string();
    let app_handle = app.clone();
    let _ = win.with_webview(move |wv| {
        let ctrl = wv.controller();
        let Ok(core) = (unsafe { ctrl.CoreWebView2() }) else {
            return;
        };
        let label_cb = label.clone();
        let app_cb = app_handle.clone();
        let last_mend_ms = Arc::new(AtomicU64::new(0));
        let handler = ProcessFailedEventHandler::create(Box::new(
            move |sender: Option<ICoreWebView2>,
                  args: Option<ICoreWebView2ProcessFailedEventArgs>| {
                let kind = args.and_then(|a| {
                    let mut k = Default::default();
                    unsafe { a.ProcessFailedKind(&mut k) }.ok().map(|_| k)
                });
                tracing::warn!(window = %label_cb, ?kind, "webview2 process failed");

                let now = monotonic_now_ms();
                let prev = last_mend_ms.load(Ordering::Relaxed);
                if prev > 0 && now.saturating_sub(prev) < MEND_COOLDOWN_MS {
                    return Ok(());
                }
                last_mend_ms.store(now, Ordering::Relaxed);

                if kind == Some(COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED) {
                    let app_r = app_cb.clone();
                    let label_r = label_cb.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = app_r.run_on_main_thread({
                            let app_i = app_r.clone();
                            let label_i = label_r.clone();
                            move || {
                                if let Some(w) = app_i.get_webview_window(&label_i) {
                                    let _ = w.with_webview(|wv| unsafe {
                                        let _ = wv.controller().SetIsVisible(false);
                                    });
                                }
                            }
                        });
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        let _ = app_r.run_on_main_thread({
                            let app_i = app_r.clone();
                            let label_i = label_r.clone();
                            move || {
                                if let Some(w) = app_i.get_webview_window(&label_i) {
                                    if w.is_visible().unwrap_or(false) {
                                        set_webview2_state(&w, true);
                                    }
                                }
                            }
                        });
                    });
                } else if kind != Some(COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED) {
                    if let Some(core) = sender {
                        let _ = unsafe { core.Reload() };
                    }
                }
                Ok(())
            },
        ));
        let mut token = 0i64;
        let _ = unsafe { core.add_ProcessFailed(&handler, &mut token) };
    });
}

/// Atomically position, resize, show, and focus the tray panel on Windows
/// without invoking tao's synthetic `SendInput(VK_LMENU)` fallback.
pub fn show_windows_panel<R: Runtime>(
    panel: &tauri::WebviewWindow<R>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    if let Ok(raw) = panel.hwnd() {
        let hwnd = HWND(raw.0);
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(hwnd);
        }
    } else {
        let _ = panel.set_position(tauri::PhysicalPosition::new(x, y));
        let _ = panel.set_size(tauri::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
        let _ = panel.show();
    }
    set_webview2_state(panel, true);
}

/// Atomically move & resize an already visible tray panel without stealing focus.
pub fn resize_windows_panel_atomic<R: Runtime>(
    panel: &tauri::WebviewWindow<R>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    if let Ok(raw) = panel.hwnd() {
        let hwnd = HWND(raw.0);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    } else {
        let _ = panel.set_size(tauri::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
        let _ = panel.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

pub fn hide_windows_window<R: Runtime>(win: &tauri::WebviewWindow<R>) {
    set_webview2_state(win, false);
    let _ = win.hide();
}

/// True if the foreground HWND belongs to `win` or one of its child WebView2
/// HWNDs (`Chrome_WidgetWin_*`), preventing false blur hides during child focus handoff.
pub fn is_window_or_child_foreground<R: Runtime>(win: &tauri::WebviewWindow<R>) -> bool {
    let Ok(raw) = win.hwnd() else {
        return false;
    };
    let hwnd = HWND(raw.0);
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        fg == hwnd || IsChild(hwnd, fg).as_bool()
    }
}

pub fn show_windows_main<R: Runtime>(win: &tauri::WebviewWindow<R>) {
    let _ = win.unminimize();
    let _ = win.show();
    if let Ok(raw) = win.hwnd() {
        let hwnd = HWND(raw.0);
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetForegroundWindow(hwnd);
        }
    }
    set_webview2_state(win, true);
}
