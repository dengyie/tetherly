// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Off-hook foreground fullscreen detector used for optional fullscreen auto-lock.
//! MUST only be called from a periodic background task — never inside LL hook callbacks.

/// Shared pure geometry predicate: returns true if a window rect covers the entire
/// monitor within a 2 px tolerance (excluding zero-sized rects).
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
            [
                win_rect.left,
                win_rect.top,
                win_rect.right,
                win_rect.bottom,
            ],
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
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *const c_void;
        fn CGRectMakeWithDictionaryRepresentation(
            dict: *const c_void,
            rect: *mut CGRect,
        ) -> u8;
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

    let bounds = CGDisplayBounds(CGMainDisplayID());
    if bounds.size.width <= 1.0 || bounds.size.height <= 1.0 {
        return false;
    }
    let self_pid = std::process::id() as i32;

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

        let mut menu_bar_present = false;
        let mut fullscreen_app_present = false;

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
                {
                    continue;
                }
                if layer == 24 {
                    menu_bar_present = true;
                    continue;
                }
                if layer != 0 {
                    continue;
                }
                let mut owner_pid: i32 = 0;
                let pid_val = CFDictionaryGetValue(dict, k_pid);
                if !pid_val.is_null()
                    && CFNumberGetValue(
                        pid_val,
                        K_CF_NUMBER_SINT32_TYPE,
                        &mut owner_pid as *mut i32 as *mut c_void,
                    ) != 0
                    && owner_pid == self_pid
                {
                    continue;
                }
                let mut owner_buf = [0i8; 128];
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
                    "Finder" | "Dock" | "Window Server" | "Wallpaper" | "Control Center"
                ) {
                    continue;
                }
                let bounds_val = CFDictionaryGetValue(dict, k_bounds);
                if bounds_val.is_null() {
                    continue;
                }
                let mut wr = CGRect::default();
                if CGRectMakeWithDictionaryRepresentation(bounds_val, &mut wr) != 0
                    && rect_covers_monitor(
                        [
                            wr.origin.x as i32,
                            wr.origin.y as i32,
                            (wr.origin.x + wr.size.width) as i32,
                            (wr.origin.y + wr.size.height) as i32,
                        ],
                        [
                            bounds.origin.x as i32,
                            bounds.origin.y as i32,
                            (bounds.origin.x + bounds.size.width) as i32,
                            (bounds.origin.y + bounds.size.height) as i32,
                        ],
                    )
                {
                    fullscreen_app_present = true;
                    break;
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
        fullscreen_app_present && !menu_bar_present
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_covers_monitor_tolerance() {
        assert!(rect_covers_monitor([0, 0, 1920, 1080], [0, 0, 1920, 1080]));
        assert!(rect_covers_monitor([1, 1, 1919, 1079], [0, 0, 1920, 1080]));
        assert!(!rect_covers_monitor([0, 40, 1920, 1080], [0, 0, 1920, 1080]));
        assert!(!rect_covers_monitor([0, 0, 1920, 1040], [0, 0, 1920, 1080]));
        assert!(!rect_covers_monitor([0, 0, 0, 0], [0, 0, 0, 0]));
    }
}
