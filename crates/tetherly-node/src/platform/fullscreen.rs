// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Off-hook foreground fullscreen detector used for optional fullscreen auto-lock.
//! MUST only be called from a periodic background task — never inside LL hook callbacks.

/// Shared pure geometry predicate: returns true if a window rect covers the entire
/// monitor within a 2 px tolerance (excluding zero-sized rects).
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn rect_covers_monitor(win: [i32; 4], mon: [i32; 4]) -> bool {
    let [win_left, win_top, win_right, win_bottom] = win;
    let [mon_left, mon_top, mon_right, mon_bottom] = mon;
    if mon_right <= mon_left || mon_bottom <= mon_top {
        return false;
    }
    const TOL: i32 = 2;
    win_left <= mon_left + TOL
        && win_top <= mon_top + TOL
        && win_right >= mon_right - TOL
        && win_bottom >= mon_bottom - TOL
}

/// macOS display-coverage predicate supporting notched MacBooks (where native
/// fullscreen starts below the ~37-38 pt notch inset) as well as exact/game
/// fullscreen covering the entire display.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn macos_window_covers_display(wr: [f64; 4], disp: [f64; 4]) -> bool {
    let [wx, wy, ww, wh] = wr;
    let [dx, dy, dw, dh] = disp;
    if dw <= 1.0 || dh <= 1.0 || ww <= 1.0 || wh <= 1.0 {
        return false;
    }
    const TOL: f64 = 2.0;
    const NOTCH_MAX_INSET: f64 = 44.0;
    (wx - dx).abs() <= TOL
        && ((wx + ww) - (dx + dw)).abs() <= TOL
        && wy >= dy - TOL
        && wy <= dy + NOTCH_MAX_INSET
        && ((wy + wh) - (dy + dh)).abs() <= TOL
        && wh >= dh - (NOTCH_MAX_INSET + TOL)
}

/// Returns true when a macOS `layer == 24` menu bar window overlaps `disp`
/// at its top edge (excluding off-screen auto-hidden menu bars).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn macos_menubar_on_display(wr: [f64; 4], disp: [f64; 4]) -> bool {
    let [wx, wy, ww, wh] = wr;
    let [dx, dy, dw, dh] = disp;
    if ww <= 1.0 || wh < 1.0 || dw <= 1.0 || dh <= 1.0 {
        return false;
    }
    let x_overlap = (wx + ww).min(dx + dw) - wx.max(dx);
    let y_overlap = (wy + wh).min(dy + dh) - wy.max(dy);
    x_overlap > 1.0
        && y_overlap > 0.0
        && wy >= dy - 2.0
        && wy <= dy + 44.0
        && wh <= 80.0
        && ww >= dw * 0.5
}

/// Per-display fullscreen decision: true iff at least one display is covered by
/// the frontmost app AND that same display has no active menu bar (`layer == 24`).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn macos_displays_indicate_fullscreen(
    covered_displays: &[bool],
    has_menubar_on: &[bool],
) -> bool {
    covered_displays
        .iter()
        .zip(has_menubar_on.iter())
        .any(|(&covered, &has_menubar)| covered && !has_menubar)
}

/// Returns true if the active foreground application appears to be running in
/// fullscreen or exclusive presentation mode on Windows or macOS.
pub fn is_foreground_fullscreen() -> bool {
    #[cfg(windows)]
    {
        windows_is_foreground_fullscreen()
    }
    #[cfg(target_os = "macos")]
    {
        macos_is_foreground_fullscreen()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

#[cfg(windows)]
fn windows_is_foreground_fullscreen() -> bool {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::Shell::{
        SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE,
        QUNS_RUNNING_D3D_FULL_SCREEN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowRect, IsIconic, IsWindowVisible,
    };

    unsafe {
        let mut state = 0i32;
        if SHQueryUserNotificationState(&mut state) >= 0
            && (state == QUNS_BUSY
                || state == QUNS_RUNNING_D3D_FULL_SCREEN
                || state == QUNS_PRESENTATION_MODE)
        {
            return true;
        }

        let hwnd = GetForegroundWindow();
        if hwnd.is_null() || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return false;
        }

        let mut cls_buf = [0u16; 128];
        let cls_len = GetClassNameW(hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
        if cls_len > 0 {
            let cls = String::from_utf16_lossy(&cls_buf[..cls_len as usize]);
            if matches!(
                cls.as_str(),
                "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "TetherlyCursorShield"
            ) {
                return false;
            }
        }

        let mut win_rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut win_rect) == 0 {
            return false;
        }

        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if mon.is_null() {
            return false;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            rcWork: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            dwFlags: 0,
        };
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return false;
        }

        rect_covers_monitor(
            [win_rect.left, win_rect.top, win_rect.right, win_rect.bottom],
            [
                mi.rcMonitor.left,
                mi.rcMonitor.top,
                mi.rcMonitor.right,
                mi.rcMonitor.bottom,
            ],
        )
    }
}

#[cfg(target_os = "macos")]
fn macos_is_foreground_fullscreen() -> bool {
    use objc2_core_foundation::CGRect;
    use objc2_core_graphics::{CGDisplayBounds, CGMainDisplayID};
    use std::ffi::c_void;

    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT32_TYPE: isize = 3;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetActiveDisplayList(
            max_displays: u32,
            active_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *const c_void;
        fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut CGRect) -> u8;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFArrayGetCount(the_array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(the_array: *const c_void, idx: isize) -> *const c_void;
        fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> u8;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const std::ffi::c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut std::ffi::c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(cf: *const c_void);
    }

    let self_pid = std::process::id() as i32;
    let front_pid = objc2::rc::autoreleasepool(|_| {
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|app| app.processIdentifier())
            .unwrap_or(0)
    });
    if front_pid <= 0 || front_pid == self_pid {
        return false;
    }

    let mut count: u32 = 0;
    let mut display_ids: Vec<u32> = Vec::new();
    let err = unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) };
    if err == 0 && count > 0 {
        display_ids.resize(count as usize, 0);
        let mut actual: u32 = 0;
        let err2 = unsafe { CGGetActiveDisplayList(count, display_ids.as_mut_ptr(), &mut actual) };
        if err2 == 0 && actual > 0 {
            display_ids.truncate(actual as usize);
        } else {
            display_ids.clear();
        }
    }
    if display_ids.is_empty() {
        display_ids.push(CGMainDisplayID());
    }
    let displays: Vec<[f64; 4]> = display_ids
        .into_iter()
        .map(|id| {
            let b = CGDisplayBounds(id);
            [b.origin.x, b.origin.y, b.size.width, b.size.height]
        })
        .filter(|d| d[2] > 1.0 && d[3] > 1.0)
        .collect();
    if displays.is_empty() {
        return false;
    }

    unsafe {
        let list = CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        );
        if list.is_null() {
            return false;
        }
        let k_layer = CFStringCreateWithCString(
            std::ptr::null(),
            c"kCGWindowLayer".as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let k_bounds = CFStringCreateWithCString(
            std::ptr::null(),
            c"kCGWindowBounds".as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let k_pid = CFStringCreateWithCString(
            std::ptr::null(),
            c"kCGWindowOwnerPID".as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let k_owner = CFStringCreateWithCString(
            std::ptr::null(),
            c"kCGWindowOwnerName".as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );

        let mut has_menubar_on = vec![false; displays.len()];
        let mut covered_displays = vec![false; displays.len()];

        if !k_layer.is_null() && !k_bounds.is_null() && !k_pid.is_null() && !k_owner.is_null() {
            let count = CFArrayGetCount(list);
            let mut idx = 0;
            while idx < count {
                let dict = CFArrayGetValueAtIndex(list, idx);
                idx += 1;
                if dict.is_null() {
                    continue;
                }
                let mut layer: i32 = -1;
                let layer_val = CFDictionaryGetValue(dict, k_layer);
                if layer_val.is_null()
                    || CFNumberGetValue(
                        layer_val,
                        K_CF_NUMBER_SINT32_TYPE,
                        &mut layer as *mut i32 as *mut c_void,
                    ) == 0
                    || layer < 0
                {
                    continue;
                }

                let bounds_val = CFDictionaryGetValue(dict, k_bounds);
                if bounds_val.is_null() {
                    continue;
                }
                let mut wr = CGRect::default();
                if CGRectMakeWithDictionaryRepresentation(bounds_val, &mut wr) == 0 {
                    continue;
                }
                let wr_arr = [wr.origin.x, wr.origin.y, wr.size.width, wr.size.height];

                let mut owner_pid: i32 = 0;
                let pid_val = CFDictionaryGetValue(dict, k_pid);
                let has_pid = !pid_val.is_null()
                    && CFNumberGetValue(
                        pid_val,
                        K_CF_NUMBER_SINT32_TYPE,
                        &mut owner_pid as *mut i32 as *mut c_void,
                    ) != 0;

                if layer == 24 {
                    if !has_pid || owner_pid != front_pid {
                        for (disp_idx, &disp) in displays.iter().enumerate() {
                            if macos_menubar_on_display(wr_arr, disp) {
                                has_menubar_on[disp_idx] = true;
                            }
                        }
                    }
                    continue;
                }

                if !has_pid || owner_pid != front_pid {
                    continue;
                }

                let mut owner_buf = [0 as std::ffi::c_char; 128];
                let owner_val = CFDictionaryGetValue(dict, k_owner);
                let owner_name = if !owner_val.is_null()
                    && CFStringGetCString(
                        owner_val,
                        owner_buf.as_mut_ptr(),
                        owner_buf.len() as isize,
                        K_CF_STRING_ENCODING_UTF8,
                    ) != 0
                {
                    std::ffi::CStr::from_ptr(owner_buf.as_ptr())
                        .to_string_lossy()
                        .into_owned()
                } else {
                    String::new()
                };
                if matches!(
                    owner_name.as_str(),
                    "Dock" | "Window Server" | "Wallpaper" | "Control Center"
                ) {
                    continue;
                }

                for (disp_idx, &disp) in displays.iter().enumerate() {
                    if macos_window_covers_display(wr_arr, disp) {
                        covered_displays[disp_idx] = true;
                    }
                }
            }
        }

        if !k_layer.is_null() {
            CFRelease(k_layer);
        }
        if !k_bounds.is_null() {
            CFRelease(k_bounds);
        }
        if !k_pid.is_null() {
            CFRelease(k_pid);
        }
        if !k_owner.is_null() {
            CFRelease(k_owner);
        }
        CFRelease(list);
        macos_displays_indicate_fullscreen(&covered_displays, &has_menubar_on)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_covers_monitor_tolerance() {
        assert!(rect_covers_monitor([0, 0, 1920, 1080], [0, 0, 1920, 1080]));
        assert!(rect_covers_monitor([1, 1, 1919, 1079], [0, 0, 1920, 1080]));
        assert!(!rect_covers_monitor(
            [0, 40, 1920, 1080],
            [0, 0, 1920, 1080]
        ));
        assert!(!rect_covers_monitor([0, 0, 1920, 1040], [0, 0, 1920, 1080]));
        assert!(!rect_covers_monitor([0, 0, 0, 0], [0, 0, 0, 0]));
    }

    #[test]
    fn macos_window_covers_display_supports_notched_and_secondary_displays() {
        // Notched MacBook Pro 14" (1512x982) native Space fullscreen (below 38 pt notch).
        let mbp_disp = [0.0, 0.0, 1512.0, 982.0];
        assert!(macos_window_covers_display(
            [0.0, 38.0, 1512.0, 944.0],
            mbp_disp
        ));
        // Notched MacBook Air (1470x956) fullscreen (below 37 pt notch).
        let mba_disp = [0.0, 0.0, 1470.0, 956.0];
        assert!(macos_window_covers_display(
            [0.0, 37.0, 1470.0, 919.0],
            mba_disp
        ));
        // Normal window above Dock does not cover bottom edge.
        assert!(!macos_window_covers_display(
            [0.0, 38.0, 1512.0, 870.0],
            mbp_disp
        ));
        // Exclusive fullscreen game covering full display (origin.y = 0).
        let ext_disp = [1512.0, 0.0, 1920.0, 1080.0];
        assert!(macos_window_covers_display(
            [1512.0, 0.0, 1920.0, 1080.0],
            ext_disp
        ));
        // Left-side negative-origin secondary monitor.
        let left_disp = [-1920.0, 0.0, 1920.0, 1080.0];
        assert!(macos_window_covers_display(
            [-1920.0, 0.0, 1920.0, 1080.0],
            left_disp
        ));
        // Window spanning across two monitors must not match single display.
        assert!(!macos_window_covers_display(
            [0.0, 0.0, 3432.0, 982.0],
            mbp_disp
        ));
    }

    #[test]
    fn macos_menubar_and_per_display_fullscreen_decision() {
        let disp0 = [0.0, 0.0, 1512.0, 982.0];
        let disp1 = [1512.0, 0.0, 1920.0, 1080.0];

        // Visible menubar overlaps only its own display.
        assert!(macos_menubar_on_display([0.0, 0.0, 1512.0, 38.0], disp0));
        assert!(!macos_menubar_on_display([0.0, 0.0, 1512.0, 38.0], disp1));
        assert!(macos_menubar_on_display([1512.0, 0.0, 1920.0, 24.0], disp1));
        // Off-screen auto-hidden menubar above top edge does not count.
        assert!(!macos_menubar_on_display([0.0, -24.0, 1512.0, 24.0], disp0));

        // Display 0 fullscreen (no menubar), Display 1 desktop (has menubar) -> fullscreen = true.
        assert!(macos_displays_indicate_fullscreen(
            &[true, false],
            &[false, true]
        ));
        // Neither display covered, even if Display 1 lacks a menubar -> fullscreen = false.
        assert!(!macos_displays_indicate_fullscreen(
            &[false, false],
            &[true, false]
        ));
        // Covered display still has a visible menubar -> fullscreen = false.
        assert!(!macos_displays_indicate_fullscreen(
            &[true, false],
            &[true, false]
        ));
    }
}
