// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Cross-screen file-drag probe (v0.2.89).
//!
//! When the cursor leaves a screen with LMB held, the node asks "is an OS
//! file drag in flight, and which files does it carry?":
//!
//! - macOS: the system drag pasteboard (`NSPasteboardNameDrag`). Its
//!   `changeCount` bumps on every drag start, so a count that moved since the
//!   button went down proves *this* gesture is a drag (stale contents from an
//!   older drag never qualify).
//! - Windows: only an OLE drop target can see a foreign drag's data. The
//!   daemon (LocalSystem, session 0 desktop) spawns `tetherly drag-probe` as
//!   the console user; it parks a 1-alpha topmost window under the cursor,
//!   nudges the cursor so the source's `DoDragDrop` loop hit-tests it, reads
//!   `CF_HDROP` in `DragEnter` (refusing the drop), and posts the paths back
//!   to `POST /api/v1/drag/probe`.
//!
//! INVARIANTS:
//! - The probe never accepts a drop (`DROPEFFECT_NONE`); the caller cancels
//!   the OS drag with Esc afterwards, so nothing lands locally.
//! - Only absolute local paths leave this module.

/// Drag pasteboard change counter; `None` where no such pasteboard exists.
#[cfg(target_os = "macos")]
pub fn drag_pasteboard_change_count() -> Option<i64> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag};
    let pb = NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag });
    Some(pb.changeCount() as i64)
}

#[cfg(not(target_os = "macos"))]
pub fn drag_pasteboard_change_count() -> Option<i64> {
    None
}

/// File paths currently on the drag pasteboard (macOS); empty elsewhere.
#[cfg(target_os = "macos")]
pub fn drag_pasteboard_files() -> Vec<String> {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::ClassType;
    use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag};
    use objc2_foundation::{NSArray, NSDictionary, NSString, NSURL};
    let pb = NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag });
    let classes = NSArray::from_slice(&[<NSURL as ClassType>::class()]);
    let options: Option<&NSDictionary<NSString, AnyObject>> = None;
    let urls: Retained<NSArray<AnyObject>> =
        match unsafe { pb.readObjectsForClasses_options(&classes, options) } {
            Some(arr) => arr,
            None => return Vec::new(),
        };
    let mut paths = Vec::new();
    for url in urls.iter() {
        let Ok(url) = url.downcast::<NSURL>() else {
            continue;
        };
        if url.isFileURL() {
            if let Some(path) = url.path() {
                paths.push(path.to_string());
            }
        }
    }
    paths
}

/// Type identifiers on the drag pasteboard (macOS), for probe diagnostics
/// when a drag carried no file URLs.
#[cfg(target_os = "macos")]
pub fn drag_pasteboard_types() -> Vec<String> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag};
    let pb = NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag });
    pb.types()
        .map(|arr| arr.iter().take(16).map(|t| t.to_string()).collect())
        .unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
pub fn drag_pasteboard_files() -> Vec<String> {
    Vec::new()
}

/// Launch the Windows probe child for `probe_id`; it reports through the
/// loopback API. Errors are human-readable spawn failures.
#[cfg(windows)]
pub fn spawn_drag_probe(ui_port: u16, probe_id: u64) -> Result<(), String> {
    spawn_helper(
        ui_port,
        &[
            "drag-probe".to_string(),
            "--ui-port".into(),
            ui_port.to_string(),
            "--probe-id".into(),
            probe_id.to_string(),
        ],
    )
}

#[cfg(windows)]
fn process_is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            &mut elev as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(tok);
        ok != 0 && elev.TokenIsElevated != 0
    }
}

/// Launch a helper at Medium IL using Explorer's primary token when the daemon
/// runs as an elevated Administrator (High IL) rather than LocalSystem, so
/// UIPI never blocks Explorer's `DoDragDrop` from delivering `DragEnter` to
/// `drag-probe` or receiving drops from `drag-source`.
#[cfg(windows)]
fn try_spawn_via_shell_user_token(
    app: &str,
    line: &str,
    token_env: Option<&str>,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ADJUST_DEFAULT,
        TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

    #[link(name = "advapi32")]
    extern "system" {
        fn CreateProcessWithTokenW(
            htoken: HANDLE,
            dwlogonflags: u32,
            lpapplicationname: *const u16,
            lpcommandline: *mut u16,
            dwcreationflags: u32,
            lpenvironment: *const core::ffi::c_void,
            lpcurrentdirectory: *const u16,
            lpstartupinfo: *const STARTUPINFOW,
            lpprocessinformation: *mut PROCESS_INFORMATION,
        ) -> i32;
    }

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    unsafe {
        let shell_hwnd = GetShellWindow();
        if shell_hwnd.is_null() {
            return Err("no shell window".into());
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell_hwnd, &mut pid);
        if pid == 0 {
            return Err("shell pid is 0".into());
        }
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_h.is_null() {
            return Err(format!(
                "OpenProcess(shell): {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut shell_tok: HANDLE = std::ptr::null_mut();
        let tok_ok = OpenProcessToken(proc_h, TOKEN_DUPLICATE | TOKEN_QUERY, &mut shell_tok);
        CloseHandle(proc_h);
        if tok_ok == 0 {
            return Err(format!(
                "OpenProcessToken(shell): {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut primary_tok: HANDLE = std::ptr::null_mut();
        let dup_ok = DuplicateTokenEx(
            shell_tok,
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut primary_tok,
        );
        CloseHandle(shell_tok);
        if dup_ok == 0 {
            return Err(format!(
                "DuplicateTokenEx(shell): {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut raw_env: *mut core::ffi::c_void = std::ptr::null_mut();
        let have_env =
            CreateEnvironmentBlock(&mut raw_env, primary_tok, 0) != 0 && !raw_env.is_null();
        let extra: Vec<(&str, &str)> = token_env
            .iter()
            .map(|&t| ("TETHERLY_API_TOKEN", t))
            .collect();
        let env_block: Option<Vec<u16>> = if have_env {
            let base = super::opener_session::read_raw_env_utf16(raw_env);
            DestroyEnvironmentBlock(raw_env);
            Some(super::opener_session::build_unicode_env_block(
                Some(&base),
                &extra,
            ))
        } else if !extra.is_empty() {
            Some(super::opener_session::build_unicode_env_block(None, &extra))
        } else {
            None
        };
        let app_w = wide(app);
        let mut cmd_w = wide(line);
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let flags = CREATE_NO_WINDOW
            | if env_block.is_some() {
                CREATE_UNICODE_ENVIRONMENT
            } else {
                0
            };
        let env_ptr = env_block
            .as_ref()
            .map(|b| b.as_ptr() as *const core::ffi::c_void)
            .unwrap_or(std::ptr::null());
        let ok = CreateProcessWithTokenW(
            primary_tok,
            0,
            app_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            flags,
            env_ptr,
            std::ptr::null(),
            &si,
            &mut pi,
        );
        let err = std::io::Error::last_os_error();
        CloseHandle(primary_tok);
        if ok == 0 {
            return Err(format!("CreateProcessWithTokenW: {err}"));
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        Ok(())
    }
}

/// Launch `tetherly <args>` in the console user's session (the daemon runs
/// as LocalSystem on session 0, which has no interactive desktop), passing
/// the loopback API token through the environment.
#[cfg(windows)]
pub(crate) fn spawn_helper(ui_port: u16, args: &[String]) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let exe_str = exe.to_string_lossy().into_owned();
    let token = tetherly_loopback::api_token_for(ui_port);
    let line = std::iter::once(exe_str.clone())
        .chain(args.iter().cloned())
        .map(|a| quote_arg(&a))
        .collect::<Vec<_>>()
        .join(" ");
    if crate::cred::process_runs_as_local_system() {
        let env: Vec<(&str, &str)> = token
            .iter()
            .map(|t| ("TETHERLY_API_TOKEN", t.as_str()))
            .collect();
        let child = crate::platform::spawn_as_console_user(&exe_str, &line, &env)
            .map_err(|e| format!("spawn as console user: {e}"))?;
        unsafe {
            CloseHandle(child.thread);
            CloseHandle(child.process);
        }
        Ok(())
    } else {
        if process_is_elevated()
            && try_spawn_via_shell_user_token(&exe_str, &line, token.as_deref()).is_ok()
        {
            return Ok(());
        }
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(args).creation_flags(CREATE_NO_WINDOW);
        if let Some(t) = &token {
            cmd.env("TETHERLY_API_TOKEN", t);
        }
        cmd.spawn().map(|_| ()).map_err(|e| format!("spawn: {e}"))
    }
}

#[cfg(not(windows))]
pub fn spawn_drag_probe(_ui_port: u16, _probe_id: u64) -> Result<(), String> {
    Err("drag probe child is Windows-only".into())
}

/// Windows CRT argument quoting (inverse of the child's argv parsing).
#[cfg(any(windows, test))]
fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.chars().any(|c| matches!(c, ' ' | '\t' | '"')) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in a.chars() {
        if c == '\\' {
            backslashes += 1;
            continue;
        }
        if c == '"' {
            out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n('\\', backslashes));
        }
        out.push(c);
        backslashes = 0;
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Body of `tetherly drag-probe`: find the in-flight drag's files and post
/// them to the daemon. Always reports (an empty list means "no file drag"),
/// so the daemon's waiter never has to time out on a healthy child.
#[cfg(windows)]
pub fn run_drag_probe_process(ui_port: u16, probe_id: u64) -> i32 {
    let (paths, cursor_x, cursor_y, nudges) =
        win::probe_paths(std::time::Duration::from_millis(400));
    tracing::info!(
        probe_id,
        files = paths.len(),
        cursor_x,
        cursor_y,
        nudges,
        "drag probe finished"
    );
    let body = serde_json::json!({ "probe_id": probe_id, "paths": paths });
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::warn!(error = %e, "drag probe: no tokio runtime");
            return 1;
        }
    };
    let res = runtime.block_on(tetherly_loopback::loopback_post(
        ui_port,
        "/api/v1/drag/probe",
        &serde_json::to_vec(&body).unwrap_or_default(),
    ));
    match res {
        Ok((code, _)) if code < 300 => 0,
        Ok((code, _)) => {
            tracing::warn!(code, "drag probe report refused");
            1
        }
        Err(e) => {
            tracing::warn!(error = %e, "drag probe report failed");
            1
        }
    }
}

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use windows::core::implement;
    use windows::Win32::Foundation::POINTL;
    use windows::Win32::System::Com::{IDataObject, FORMATETC};
    use windows::Win32::System::Ole::{
        IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop,
        ReleaseStgMedium, RevokeDragDrop, DROPEFFECT,
    };
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetSystemMetrics, MsgWaitForMultipleObjects, PeekMessageW, RegisterClassW, SetCursorPos,
        SetLayeredWindowAttributes, ShowWindow, TranslateMessage, LWA_ALPHA, MSG, PM_REMOVE,
        QS_ALLINPUT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SW_SHOWNOACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    const CF_HDROP: u16 = 15;
    const DROPEFFECT_NONE: DROPEFFECT = DROPEFFECT(0);
    const PROBE_SIZE: i32 = 96;

    thread_local! {
        static FOUND: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }

    fn paths_from_data_object(data: &IDataObject) -> Vec<String> {
        let fmt = FORMATETC {
            cfFormat: CF_HDROP,
            ptd: std::ptr::null_mut(),
            dwAspect: 1,
            lindex: -1,
            tymed: 1,
        };
        let mut medium = match unsafe { data.GetData(&fmt) } {
            Ok(m) => m,
            Err(_) => return Vec::new(),
        };
        if medium.tymed != 1 {
            unsafe {
                ReleaseStgMedium(&mut medium);
            }
            return Vec::new();
        }
        let hglobal = unsafe { medium.u.hGlobal };
        if hglobal.0.is_null() {
            unsafe {
                ReleaseStgMedium(&mut medium);
            }
            return Vec::new();
        }
        let hdrop = HDROP(hglobal.0);
        let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
        let mut paths = Vec::with_capacity(count.min(1024) as usize);
        for i in 0..count {
            let len = unsafe { DragQueryFileW(hdrop, i, None) } as usize;
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len + 1];
            let n = unsafe { DragQueryFileW(hdrop, i, Some(&mut buf)) };
            buf.truncate(n as usize);
            paths.push(String::from_utf16_lossy(&buf));
        }
        unsafe {
            ReleaseStgMedium(&mut medium);
        }
        paths
    }

    #[implement(IDropTarget)]
    struct ProbeTarget;

    impl IDropTarget_Impl for ProbeTarget_Impl {
        fn DragEnter(
            &self,
            pdataobj: windows::core::Ref<'_, IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            unsafe {
                *pdweffect = DROPEFFECT_NONE;
            }
            if let Ok(data) = pdataobj.ok() {
                let paths = paths_from_data_object(data);
                FOUND.with(|f| *f.borrow_mut() = Some(paths));
            } else {
                FOUND.with(|f| *f.borrow_mut() = Some(Vec::new()));
            }
            Ok(())
        }

        fn DragOver(
            &self,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            unsafe {
                *pdweffect = DROPEFFECT_NONE;
            }
            Ok(())
        }

        fn DragLeave(&self) -> windows::core::Result<()> {
            Ok(())
        }

        fn Drop(
            &self,
            _pdataobj: windows::core::Ref<'_, IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            unsafe {
                *pdweffect = DROPEFFECT_NONE;
            }
            Ok(())
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            DefWindowProcW(hwnd, msg, w, l)
        }))
        .unwrap_or(0)
    }

    fn nudge_to_pixel(px: i32, py: i32, vx: i32, vy: i32, vw: i32, vh: i32) {
        let abs_coord = |p: i32, origin: i32, extent: i32| -> i32 {
            let max_rel = extent.saturating_sub(1).max(1) as i64;
            let rel = (p - origin).clamp(0, max_rel as i32) as i64;
            ((rel * 65_535 + max_rel / 2) / max_rel) as i32
        };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: abs_coord(px, vx, vw),
                    dy: abs_coord(py, vy, vh),
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: super::super::keymap_display::TETHERLY_WIN_INJECTED_MAGIC,
                },
            },
        };
        unsafe {
            let sent = SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
            if sent > 0 {
                let mut actual = POINT { x: 0, y: 0 };
                if GetCursorPos(&mut actual) != 0 && (actual.x, actual.y) != (px, py) {
                    let _ = SetCursorPos(px, py);
                }
            }
        }
    }

    fn tap_escape() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        };
        let down = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0x1B,
                    wScan: 1,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let up = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0x1B,
                    wScan: 1,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [down, up];
        unsafe {
            SendInput(2, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Run one probe: window under the cursor, pixel-exact nudges, bounded pump.
    /// Returns `(paths, cursor_x, cursor_y, nudges)`.
    pub(super) fn probe_paths(budget: std::time::Duration) -> (Vec<String>, i32, i32, u32) {
        if unsafe { OleInitialize(None) }.is_err() {
            tracing::warn!("drag probe: OleInitialize refused");
            return (Vec::new(), 0, 0, 0);
        }
        let res = probe_inner(budget);
        unsafe { OleUninitialize() };
        res
    }

    fn probe_inner(budget: std::time::Duration) -> (Vec<String>, i32, i32, u32) {
        let class = wide("TetherlyDragProbe");
        let title = wide("");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: std::ptr::null_mut(),
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        unsafe { RegisterClassW(&wc) };
        let mut pt = POINT { x: 0, y: 0 };
        let (vx, vy, vw, vh) = unsafe {
            GetCursorPos(&mut pt);
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        };
        let win_w = PROBE_SIZE.min(vw);
        let win_h = PROBE_SIZE.min(vh);
        let wx = (pt.x - win_w / 2).clamp(vx, vx + vw - win_w);
        let wy = (pt.y - win_h / 2).clamp(vy, vy + vh - win_h);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                wx,
                wy,
                win_w,
                win_h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            tracing::warn!("drag probe: CreateWindowExW failed");
            return (Vec::new(), pt.x, pt.y, 0);
        }
        unsafe {
            // Alpha 1: invisible to the eye but still hit-tested by OLE.
            SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let target: IDropTarget = ProbeTarget.into();
        let hwnd_win = windows::Win32::Foundation::HWND(hwnd);
        if unsafe { RegisterDragDrop(hwnd_win, &target) }.is_err() {
            tracing::warn!("drag probe: RegisterDragDrop refused");
            unsafe { DestroyWindow(hwnd) };
            return (Vec::new(), pt.x, pt.y, 0);
        }
        // Step inward across screen pixels so DPI scaling / pointer ballistics /
        // edge clamping at x=0 cannot swallow the nudge.
        let step_x = if pt.x + 6 < vx + vw { 4 } else { -4 };
        let step_y = if pt.y + 6 < vy + vh { 2 } else { -2 };
        let start = std::time::Instant::now();
        let mut nudges = 0u32;
        let mut result = None;
        while start.elapsed() < budget {
            let due = start.elapsed().as_millis() as u32 / 40;
            if nudges <= due && nudges < 8 {
                if nudges % 2 == 0 {
                    nudge_to_pixel(pt.x + step_x, pt.y + step_y, vx, vy, vw, vh);
                } else {
                    nudge_to_pixel(pt.x, pt.y, vx, vy, vw, vh);
                }
                nudges += 1;
            }
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if let Some(found) = FOUND.with(|f| f.borrow_mut().take()) {
                result = Some(found);
                break;
            }
            unsafe { MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 15, QS_ALLINPUT) };
        }
        if nudges % 2 == 1 {
            nudge_to_pixel(pt.x, pt.y, vx, vy, vw, vh);
        }
        unsafe {
            let _ = RevokeDragDrop(hwnd_win);
            DestroyWindow(hwnd);
        }
        // If DragEnter fired (`result` is `Some`) with no CF_HDROP paths (e.g.
        // browser text/image or virtual shell item), cancel the source's OLE
        // drag with Esc before the daemon injects LEFTUP so nothing drops onto
        // the window underneath the center park point.
        if result.as_ref().is_some_and(Vec::is_empty) {
            tap_escape();
        }
        (result.unwrap_or_default(), pt.x, pt.y, nudges)
    }
}

#[cfg(test)]
mod tests {
    use super::quote_arg;

    #[test]
    fn quote_arg_wraps_spaces_and_escapes_quotes() {
        assert_eq!(quote_arg("drag-probe"), "drag-probe");
        assert_eq!(
            quote_arg(r"C:\Program Files\x.exe"),
            r#""C:\Program Files\x.exe""#
        );
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
    }
}
