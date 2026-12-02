// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// Launch a local-scheme url through the OS handler. No shell is involved: the
/// url is passed as a single argv element, and callers only ever pass a url
/// that came from the validated allowlist.
pub struct SystemOpener;

/// Raw command line for `rundll32 url.dll,FileProtocolHandler <url>` with the
/// url as exactly one quoted argument. `None` for an empty url or one that
/// could break out of the quotes (`"`) or the line (control characters);
/// neither occurs in a Windows path or a well-formed url.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn opener_command_line(rundll32: &str, url: &str) -> Option<String> {
    if url.is_empty() || url.contains('"') || url.chars().any(char::is_control) {
        return None;
    }
    Some(format!(
        "\"{rundll32}\" url.dll,FileProtocolHandler \"{url}\""
    ))
}

/// Quote a single Windows command-line argument following CommandLineToArgvW rules.
pub fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '"'))
    {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Self-contained Session-0 → Active Interactive Session trampoline for Windows `SYSTEM` tasks.
///
/// When `TetherlySystemLauncher` starts `tetherly.exe run` as `NT AUTHORITY\SYSTEM`, Task Scheduler
/// runs the process in non-interactive Session 0 (where Win32 low-level input hooks, clipboard,
/// tray icons, and SendInput cannot see the user's `winsta0\default` desktop). Previously this
/// required an external PowerShell launcher script (`C:\ProgramData\tetherly\launch-as-system-in-session.ps1`).
///
/// If this process is `LocalSystem` AND currently in Session 0:
/// 1. Waits up to 120s for an active interactive user console session (`WTSGetActiveConsoleSessionId`
///    + `WTSQueryUserToken`), covering early boot before logon (`AtStartup`).
/// 2. Reads `LOCALAPPDATA` from that user's environment block so `--data-dir <LOCALAPPDATA>\tetherly`
///    is passed automatically unless `explicit_data_dir` was already provided.
/// 3. Duplicates the current `LocalSystem` primary token, sets `TokenSessionId` to the active console
///    session, and launches `tetherly.exe` onto `winsta0\default` with `CREATE_NO_WINDOW`.
/// 4. Returns `Some(0)` so the Session-0 trampoline exits cleanly without holding locks or sockets.
///
/// Returns `None` when not on Windows, not `LocalSystem`, or already inside the interactive session.
#[cfg(windows)]
pub fn maybe_relaunch_system_into_console_session(
    effective_args: &[String],
    explicit_data_dir: Option<&std::path::Path>,
) -> Option<i32> {
    if !crate::cred::process_runs_as_local_system() {
        return None;
    }
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
        TOKEN_ALL_ACCESS,
    };
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSGetActiveConsoleSessionId, WTSQueryUserToken,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
        CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    #[link(name = "kernel32")]
    extern "system" {
        fn ProcessIdToSessionId(dwProcessId: u32, pSessionId: *mut u32) -> i32;
    }

    unsafe {
        let mut my_session: u32 = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut my_session) == 0 || my_session != 0 {
            return None;
        }

        // In Session 0 as LocalSystem: wait up to 120s for an interactive console user.
        let mut target_session: u32 = u32::MAX;
        let mut user_token: HANDLE = std::ptr::null_mut();
        for _ in 0..240 {
            let s = WTSGetActiveConsoleSessionId();
            if s != 0 && s != u32::MAX {
                let mut tok: HANDLE = std::ptr::null_mut();
                if WTSQueryUserToken(s, &mut tok) != 0 && !tok.is_null() {
                    target_session = s;
                    user_token = tok;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        if user_token.is_null() || target_session == u32::MAX {
            // Nobody logged in within 120s; exit 0 cleanly so the `AtLogOn` trigger handles logon.
            return Some(0);
        }

        // Extract the console user's LOCALAPPDATA if --data-dir was not explicitly passed.
        let mut inferred_data_dir: Option<std::path::PathBuf> = None;
        if explicit_data_dir.is_none() {
            let mut raw_env: *mut core::ffi::c_void = std::ptr::null_mut();
            if CreateEnvironmentBlock(&mut raw_env, user_token, 0) != 0 && !raw_env.is_null() {
                let mut p = raw_env as *const u16;
                loop {
                    let mut len = 0usize;
                    while *p.add(len) != 0 {
                        len += 1;
                    }
                    if len == 0 {
                        break;
                    }
                    let entry = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                    if let Some((k, v)) = entry.split_once('=') {
                        if k.eq_ignore_ascii_case("LOCALAPPDATA") && !v.trim().is_empty() {
                            inferred_data_dir =
                                Some(std::path::PathBuf::from(v.trim()).join("tetherly"));
                            break;
                        }
                    }
                    p = p.add(len + 1);
                }
                DestroyEnvironmentBlock(raw_env);
            }
        }
        CloseHandle(user_token);

        let exe_path = match std::env::current_exe() {
            Ok(p) => p,
            Err(_) => return Some(1),
        };
        let exe_str = exe_path.to_string_lossy().into_owned();

        let mut args_to_pass: Vec<String> = Vec::with_capacity(effective_args.len() + 3);
        args_to_pass.push(exe_str.clone());
        if explicit_data_dir.is_none() {
            if let Some(dir) = &inferred_data_dir {
                args_to_pass.push("--data-dir".into());
                args_to_pass.push(dir.to_string_lossy().into_owned());
            }
        }
        if effective_args.len() > 1 {
            args_to_pass.extend(effective_args[1..].iter().cloned());
        } else {
            args_to_pass.push("run".into());
        }
        let cmd_line = args_to_pass
            .iter()
            .map(|a| quote_win_arg(a))
            .collect::<Vec<_>>()
            .join(" ");

        let mut sys_token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut sys_token) == 0 {
            return Some(1);
        }
        let mut dup_token: HANDLE = std::ptr::null_mut();
        let dup_ok = DuplicateTokenEx(
            sys_token,
            TOKEN_ALL_ACCESS,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut dup_token,
        );
        CloseHandle(sys_token);
        if dup_ok == 0 || dup_token.is_null() {
            return Some(1);
        }

        let sess_ok = SetTokenInformation(
            dup_token,
            TokenSessionId,
            (&target_session as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        if sess_ok == 0 {
            CloseHandle(dup_token);
            return Some(1);
        }

        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let exe_w = wide(&exe_str);
        let mut cmd_w = wide(&cmd_line);
        let mut desktop_w = wide(r"winsta0\default");
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop_w.as_mut_ptr();
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

        let spawned = CreateProcessAsUserW(
            dup_token,
            exe_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        );
        CloseHandle(dup_token);
        if spawned == 0 {
            return Some(1);
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        Some(0)
    }
}

#[cfg(not(windows))]
pub fn maybe_relaunch_system_into_console_session(
    _effective_args: &[String],
    _explicit_data_dir: Option<&std::path::Path>,
) -> Option<i32> {
    None
}

/// Windows: the daemon runs as LocalSystem on the interactive desktop (so it
/// can inject into elevated windows). Anything it opens must not inherit
/// that: launch the handler with the console user's token instead. Refuses
/// rather than falling back to SYSTEM when no user token is available.
#[cfg(windows)]
pub(crate) fn open_as_console_user(url: &str) -> Result<(), CoreError> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let rundll32 = format!(r"{root}\System32\rundll32.exe");
    let line = opener_command_line(&rundll32, url)
        .ok_or_else(|| CoreError::OpenRefused("unsafe characters in open target".into()))?;
    let child = spawn_as_console_user(&rundll32, &line, &[])?;
    // SAFETY: both handles were returned by CreateProcessAsUserW to us alone.
    unsafe {
        windows_sys::Win32::Foundation::CloseHandle(child.thread);
        windows_sys::Win32::Foundation::CloseHandle(child.process);
    }
    Ok(())
}

/// A process started by [`spawn_as_console_user`]: the caller owns (and
/// closes) both handles.
#[cfg(windows)]
pub(crate) struct ConsoleUserChild {
    pub(crate) process: windows_sys::Win32::Foundation::HANDLE,
    pub(crate) thread: windows_sys::Win32::Foundation::HANDLE,
    pub(crate) pid: u32,
}

/// Start `app` with the raw command line `line` on the console user's
/// desktop (`winsta0\default`) under that user's token and environment,
/// plus `extra_env` appended to the block (§227: the tray-panel child gets
/// its API token this way, never on the command line). No console window.
/// Refuses when there is no interactive console session or the token is
/// unavailable — the SYSTEM daemon never falls back to launching UI itself.
#[cfg(windows)]
pub(crate) fn spawn_as_console_user(
    app: &str,
    line: &str,
    extra_env: &[(&str, &str)],
) -> Result<ConsoleUserChild, CoreError> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSGetActiveConsoleSessionId, WTSQueryUserToken,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
        STARTUPINFOW,
    };

    let refused =
        |what: &str| CoreError::OpenRefused(format!("{what}: {}", std::io::Error::last_os_error()));
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let app_w = wide(app);
    let mut cmd = wide(line);
    let mut desktop = wide(r"winsta0\default");

    // SAFETY: plain Win32 calls; every handle / environment block acquired
    // here is released before return, and all string buffers outlive the
    // CreateProcessAsUserW call.
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if session == u32::MAX {
            return Err(CoreError::OpenRefused(
                "no interactive console session".into(),
            ));
        }
        let mut token: HANDLE = std::ptr::null_mut();
        if WTSQueryUserToken(session, &mut token) == 0 {
            return Err(refused("WTSQueryUserToken"));
        }
        let mut raw_env: *mut core::ffi::c_void = std::ptr::null_mut();
        let have_env = CreateEnvironmentBlock(&mut raw_env, token, 0) != 0;
        // Copy the user's block and append ours: a block is `VAR=value\0`
        // entries ending in an extra `\0`. Order is not significant.
        let env_block: Option<Vec<u16>> = have_env.then(|| {
            let mut out = Vec::new();
            let mut p = raw_env as *const u16;
            loop {
                let mut len = 0usize;
                while *p.add(len) != 0 {
                    len += 1;
                }
                if len == 0 {
                    break;
                }
                out.extend_from_slice(std::slice::from_raw_parts(p, len));
                out.push(0);
                p = p.add(len + 1);
            }
            for (k, v) in extra_env {
                out.extend(format!("{k}={v}").encode_utf16());
                out.push(0);
            }
            out.push(0);
            out
        });
        if have_env {
            DestroyEnvironmentBlock(raw_env);
        }
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let flags = CREATE_NO_WINDOW
            | if env_block.is_some() {
                CREATE_UNICODE_ENVIRONMENT
            } else {
                0
            };
        let env_ptr = env_block
            .as_ref()
            .map(|b| b.as_ptr() as *mut core::ffi::c_void)
            .unwrap_or(std::ptr::null_mut());
        let ok = CreateProcessAsUserW(
            token,
            app_w.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            flags,
            env_ptr,
            std::ptr::null(),
            &si,
            &mut pi,
        );
        let err = (ok == 0).then(|| refused("CreateProcessAsUserW"));
        CloseHandle(token);
        if let Some(e) = err {
            return Err(e);
        }
        Ok(ConsoleUserChild {
            process: pi.hProcess,
            thread: pi.hThread,
            pid: pi.dwProcessId,
        })
    }
}

/// Run an action command + args under the logged-in interactive console user's
/// Medium-IL token on Windows (never as `LocalSystem`), waiting up to
/// `timeout` and terminating the process cleanly if the deadline expires.
#[cfg(windows)]
pub(crate) fn run_command_as_console_user(
    command: &str,
    args: &[String],
    timeout: std::time::Duration,
) -> std::io::Result<std::process::ExitStatus> {
    use std::os::windows::process::ExitStatusExt;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
    };

    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_win_arg(command));
    for a in args {
        parts.push(quote_win_arg(a));
    }
    let line = parts.join(" ");

    let child = crate::platform::opener_session::spawn_as_console_user_resolved(&line)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;

    unsafe {
        let wait_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        let wait_res = WaitForSingleObject(child.process, wait_ms);
        if wait_res != WAIT_OBJECT_0 {
            let _ = TerminateProcess(child.process, 1);
            let _ = WaitForSingleObject(child.process, 2000);
            CloseHandle(child.thread);
            CloseHandle(child.process);
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "console-user action command timed out",
            ));
        }
        let mut code: u32 = 1;
        let _ = GetExitCodeProcess(child.process, &mut code);
        CloseHandle(child.thread);
        CloseHandle(child.process);
        Ok(std::process::ExitStatus::from_raw(code))
    }
}

/// Variant of [`spawn_as_console_user`] where `lpApplicationName` is `NULL` so
/// `CreateProcessAsUserW` resolves `command` across the user's `PATH`.
#[cfg(windows)]
fn spawn_as_console_user_resolved(line: &str) -> Result<ConsoleUserChild, CoreError> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSGetActiveConsoleSessionId, WTSQueryUserToken,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
        STARTUPINFOW,
    };

    let refused =
        |what: &str| CoreError::OpenRefused(format!("{what}: {}", std::io::Error::last_os_error()));
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let mut cmd = wide(line);
    let mut desktop = wide(r"winsta0\default");

    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if session == u32::MAX {
            return Err(CoreError::OpenRefused(
                "no interactive console session".into(),
            ));
        }
        let mut token: HANDLE = std::ptr::null_mut();
        if WTSQueryUserToken(session, &mut token) == 0 {
            return Err(refused("WTSQueryUserToken"));
        }
        let mut raw_env: *mut core::ffi::c_void = std::ptr::null_mut();
        let have_env = CreateEnvironmentBlock(&mut raw_env, token, 0) != 0;
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let flags = CREATE_NO_WINDOW
            | if have_env {
                CREATE_UNICODE_ENVIRONMENT
            } else {
                0
            };
        let ok = CreateProcessAsUserW(
            token,
            std::ptr::null(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            flags,
            if have_env {
                raw_env
            } else {
                std::ptr::null_mut()
            },
            std::ptr::null(),
            &si,
            &mut pi,
        );
        let err = (ok == 0).then(|| refused("CreateProcessAsUserW"));
        if have_env {
            DestroyEnvironmentBlock(raw_env);
        }
        CloseHandle(token);
        if let Some(e) = err {
            return Err(e);
        }
        Ok(ConsoleUserChild {
            process: pi.hProcess,
            thread: pi.hThread,
            pid: pi.dwProcessId,
        })
    }
}

impl Opener for SystemOpener {
    fn open(&self, url: &str) -> Result<(), CoreError> {
        #[cfg(windows)]
        if crate::cred::process_runs_as_local_system() {
            return open_as_console_user(url);
        }
        let mut cmd = if cfg!(target_os = "windows") {
            let mut c = std::process::Command::new("rundll32.exe");
            c.arg("url.dll,FileProtocolHandler");
            c
        } else if cfg!(target_os = "macos") {
            std::process::Command::new("open")
        } else {
            std::process::Command::new("xdg-open")
        };
        cmd.arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| CoreError::OpenRefused(e.to_string()))
    }
}

/// Records opened urls instead of launching anything.
#[derive(Clone, Default)]
pub struct MemoryOpener {
    urls: Arc<Mutex<Vec<String>>>,
}

impl MemoryOpener {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn opened(&self) -> Vec<String> {
        self.urls.lock().expect("opener").clone()
    }
}

impl Opener for MemoryOpener {
    fn open(&self, url: &str) -> Result<(), CoreError> {
        self.urls.lock().expect("opener").push(url.to_string());
        Ok(())
    }
}
