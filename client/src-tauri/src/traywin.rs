// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Windows-native WebView2 & Win32 helpers ported from Magpie (`webview2.go`,
//! `memtarget_windows.go`, `webviewmend_windows.go`, `lightweight_rule.go`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EndMenu, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW,
    IsChild, IsWindowVisible, PostMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TrackPopupMenu, ASFW_ANY, GWL_EXSTYLE, GWL_STYLE, HMENU, HWND_TOPMOST,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_DISPLAYCHANGE, WM_NCDESTROY, WM_NULL,
    WM_SETTINGCHANGE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_SYSMENU,
};
use windows_core::{w, Interface, BOOL, PCWSTR};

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
    warm_windows_tray_webview(panel);
}

/// Keep `"tray-panel"`'s WebView2 warm (visible controller, normal memory target)
/// so hiding never tears down the DirectComposition swapchain or shrinks the renderer.
pub fn warm_windows_tray_webview<R: Runtime>(win: &tauri::WebviewWindow<R>) {
    let _ = win.with_webview(|wv| {
        let ctrl = wv.controller();
        unsafe {
            if let Ok(core) = ctrl.CoreWebView2() {
                if let Ok(wv19) = core.cast::<ICoreWebView2_19>() {
                    let _ = wv19
                        .SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
                }
            }
            let mut visible = BOOL(0);
            if ctrl.IsVisible(&mut visible).is_err() || !visible.as_bool() {
                let _ = ctrl.SetIsVisible(true);
            }
        }
    });
}

/// Focus `"tray-panel"`'s WebView2 controller without toggling `SetIsVisible(false)`
/// or re-setting memory target on every hide/show cycle.
pub fn focus_windows_tray_webview<R: Runtime>(win: &tauri::WebviewWindow<R>) {
    let _ = win.with_webview(|wv| {
        let ctrl = wv.controller();
        unsafe {
            let mut visible = BOOL(0);
            if ctrl.IsVisible(&mut visible).is_err() || !visible.as_bool() {
                let _ = ctrl.SetIsVisible(true);
            }
            let _ = ctrl.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }
    });
}

/// True when `win`'s underlying Win32 HWND is currently visible (`IsWindowVisible`).
pub fn is_windows_window_visible<R: Runtime>(win: &tauri::WebviewWindow<R>) -> bool {
    let Ok(raw) = win.hwnd() else {
        return false;
    };
    unsafe { IsWindowVisible(HWND(raw.0)).as_bool() }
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
                                    if label_i == crate::trayui::TRAY_PANEL_LABEL {
                                        warm_windows_tray_webview(&w);
                                    } else if is_windows_window_visible(&w)
                                        && !w.is_minimized().unwrap_or(false)
                                    {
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
/// without invoking tao's synthetic `SendInput(VK_LMENU)` fallback or `panel.show()`
/// (`apply_diff` clobbers `WS_EX_TOOLWINDOW` and `~WS_SYSMENU`).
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
            let _ = EndMenu();
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
            let _ = SetForegroundWindow(hwnd);
        }
    } else {
        let _ = panel.set_position(tauri::PhysicalPosition::new(x, y));
        let _ = panel.set_size(tauri::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
        let _ = panel.show();
    }
    focus_windows_tray_webview(panel);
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

/// Hide `"tray-panel"` directly via Win32 `ShowWindow(hwnd, SW_HIDE)`.
///
/// `tao::Window::hide()` early-returns when `WindowFlags::VISIBLE` is `false`
/// (which happens whenever the window was shown via `SetWindowPos(..., SWP_SHOWWINDOW)`),
/// leaving a dead dark topmost HWND stuck on screen. This also keeps WebView2
/// warm (no `SetIsVisible(false)` / `LOW` memory target on hide).
pub fn hide_windows_tray_panel<R: Runtime>(win: &tauri::WebviewWindow<R>) -> bool {
    let Ok(raw) = win.hwnd() else {
        return false;
    };
    let hwnd = HWND(raw.0);
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_HIDE);
            true
        } else {
            false
        }
    }
}

pub fn hide_windows_window<R: Runtime>(win: &tauri::WebviewWindow<R>) {
    set_webview2_state(win, false);
    let _ = win.hide();
}

const TRAY_SUBCLASS_ID: usize = 0x5445_5448;
const WM_APP_SHOW_TRAY_MENU: u32 = WM_APP + 0x71;

static TRAY_MENU_OPEN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct PendingTrayMenu {
    hmenu: isize,
    fallback_x: i32,
    fallback_y: i32,
}

static PENDING_TRAY_MENU: Mutex<Option<PendingTrayMenu>> = Mutex::new(None);

struct TrayMenuGuard;

impl Drop for TrayMenuGuard {
    fn drop(&mut self) {
        TRAY_MENU_OPEN.store(false, Ordering::SeqCst);
    }
}

unsafe extern "system" fn tray_hwnd_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match msg {
        WM_APP_SHOW_TRAY_MENU => {
            if TRAY_MENU_OPEN.swap(true, Ordering::SeqCst) {
                unsafe {
                    let _ = EndMenu();
                }
                return LRESULT(0);
            }
            let _guard = TrayMenuGuard;
            let pending = PENDING_TRAY_MENU
                .lock()
                .ok()
                .and_then(|mut slot| slot.take());
            if let Some(req) = pending {
                if req.hmenu != 0 {
                    let menu = HMENU(req.hmenu as *mut core::ffi::c_void);
                    let mut pt = POINT {
                        x: req.fallback_x,
                        y: req.fallback_y,
                    };
                    unsafe {
                        let _ = EndMenu();
                        let _ = GetCursorPos(&mut pt);
                        let _ = SetForegroundWindow(hwnd);
                        let _ = TrackPopupMenu(
                            menu,
                            TPM_BOTTOMALIGN | TPM_LEFTALIGN,
                            pt.x,
                            pt.y,
                            None,
                            hwnd,
                            None,
                        );
                        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                    }
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            crate::trayui::invalidate_monitor_cache();
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(tray_hwnd_subclass_proc), uidsubclass);
            DefSubclassProc(hwnd, msg, wparam, lparam)
        },
        _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
    }))
    .unwrap_or_else(|_| unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) })
}

/// Idempotently install the Win32 subclass on `tray_hwnd` so right-click
/// `TrackPopupMenu` runs off `tao`'s event handler and display/setting changes
/// invalidate the monitor cache immediately.
pub fn install_tray_hwnd_subclass(tray_hwnd: isize) {
    if tray_hwnd == 0 {
        return;
    }
    let hwnd = HWND(tray_hwnd as *mut core::ffi::c_void);
    unsafe {
        if !GetWindowSubclass(hwnd, Some(tray_hwnd_subclass_proc), TRAY_SUBCLASS_ID, None).as_bool()
        {
            let _ = SetWindowSubclass(hwnd, Some(tray_hwnd_subclass_proc), TRAY_SUBCLASS_ID, 0);
        }
    }
}

/// Queue the native Win32 tray context menu onto `tray_hwnd`'s Win32 message
/// loop and return immediately without blocking `tao`'s event handler.
pub fn request_windows_tray_context_menu(
    tray_hwnd: isize,
    hmenu: isize,
    fallback_x: i32,
    fallback_y: i32,
) {
    if tray_hwnd == 0 || hmenu == 0 {
        return;
    }
    if let Ok(mut slot) = PENDING_TRAY_MENU.lock() {
        *slot = Some(PendingTrayMenu {
            hmenu,
            fallback_x,
            fallback_y,
        });
    }
    install_tray_hwnd_subclass(tray_hwnd);
    let hwnd = HWND(tray_hwnd as *mut core::ffi::c_void);
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_SHOW_TRAY_MENU, WPARAM(0), LPARAM(0));
    }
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
