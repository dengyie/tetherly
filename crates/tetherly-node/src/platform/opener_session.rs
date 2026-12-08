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

/// Exit code used by the interactive Windows daemon to request an immediate
/// binary-swap respawn by the Session-0 supervisor.
pub const EXIT_HOT_RESTART: i32 = 75;
/// Environment variable set on the interactive daemon child when launched by
/// the Session-0 supervisor.
pub const SUPERVISED_ENV_VAR: &str = "TETHERLY_SUPERVISED";

/// Persistent record of the most recent abnormal daemon exit observed by the
/// Session-0 supervisor (`<data_dir>/last_crash.json`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct LastCrashRecord {
    pub timestamp_ms: u64,
    pub exit_code: u32,
    pub exit_code_hex: String,
    pub consecutive_crashes: u32,
    pub exe_path: String,
}

/// True when running on Windows under the Session-0 supervisor.
pub fn is_supervised_windows() -> bool {
    #[cfg(windows)]
    {
        std::env::var(SUPERVISED_ENV_VAR).as_deref() == Ok("1")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Directory inside `data_dir` where minidump files are written.
pub fn crash_dump_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("crashes")
}

/// Read `<data_dir>/last_crash.json`, if present and valid.
pub fn read_last_crash(data_dir: &std::path::Path) -> Option<LastCrashRecord> {
    let raw = std::fs::read_to_string(data_dir.join("last_crash.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Atomically persist `<data_dir>/last_crash.json`.
pub fn save_last_crash(
    data_dir: &std::path::Path,
    record: &LastCrashRecord,
) -> std::io::Result<()> {
    crate::store::ensure_dir(data_dir)?;
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::store::atomic_write(&data_dir.join("last_crash.json"), &bytes)
}

fn count_dmp_in_dir(dir: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dmp"))
        })
        .count()
}

/// Count `*.dmp` crash dumps in `crash_dump_dir(data_dir)` plus (on Windows)
/// `%ProgramData%\Tetherly\crashes`.
pub fn count_recent_crash_dumps(data_dir: &std::path::Path) -> usize {
    let local_dir = crash_dump_dir(data_dir);
    let local_count = count_dmp_in_dir(&local_dir);
    #[cfg(windows)]
    {
        let prog_data = std::env::var_os("ProgramData")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"));
        let wer_dir = prog_data.join("Tetherly").join("crashes");
        let same_dir = match (
            std::fs::canonicalize(&local_dir),
            std::fs::canonicalize(&wer_dir),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => local_dir == wer_dir,
        };
        if !same_dir {
            return local_count.saturating_add(count_dmp_in_dir(&wer_dir));
        }
    }
    local_count
}

/// True on Windows when WER `LocalDumps\tetherly.exe` is configured in HKLM.
pub fn is_wer_local_dumps_configured() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        };
        let subkey: Vec<u16> =
            r"SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\tetherly.exe"
                .encode_utf16()
                .chain(Some(0))
                .collect();
        let mut key: HKEY = std::ptr::null_mut();
        let rc =
            unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut key) };
        if rc == ERROR_SUCCESS {
            unsafe {
                RegCloseKey(key);
            }
            true
        } else {
            false
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Exponential crash-restart backoff in milliseconds (`1s, 2s, 5s, 10s, 30s`).
pub fn crash_restart_backoff_ms(consecutive: u32) -> u64 {
    match consecutive {
        0 | 1 => 1_000,
        2 => 2_000,
        3 => 5_000,
        4 => 10_000,
        _ => 30_000,
    }
}

/// Parse an optional UTF-16 `KEY=VALUE\0...\0\0` environment block, merge
/// `extra` entries (replacing matching keys case-insensitively), sort
/// case-insensitively by key, and serialize with guaranteed `\0\0` termination.
pub fn build_unicode_env_block(base_utf16_opt: Option<&[u16]>, extra: &[(&str, &str)]) -> Vec<u16> {
    let mut entries: Vec<(String, String)> = Vec::new();
    if let Some(words) = base_utf16_opt {
        let mut start = 0usize;
        while start < words.len() {
            let rel_end = words[start..].iter().position(|&w| w == 0);
            let end = match rel_end {
                Some(0) => break,
                Some(n) => start + n,
                None => words.len(),
            };
            let entry = String::from_utf16_lossy(&words[start..end]);
            let split_at = entry
                .char_indices()
                .skip(usize::from(entry.starts_with('=')))
                .find(|&(_, c)| c == '=')
                .map(|(i, _)| i);
            if let Some(eq) = split_at {
                let k = &entry[..eq];
                let v = &entry[eq + 1..];
                if !k.is_empty() {
                    entries.push((k.to_string(), v.to_string()));
                }
            }
            start = end + 1;
        }
    }

    for (ek, ev) in extra {
        if ek.is_empty() {
            continue;
        }
        if let Some(existing) = entries.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(ek)) {
            existing.0 = (*ek).to_string();
            existing.1 = (*ev).to_string();
        } else {
            entries.push(((*ek).to_string(), (*ev).to_string()));
        }
    }

    entries.sort_by_key(|a| a.0.to_ascii_lowercase());

    if entries.is_empty() {
        return vec![0u16, 0u16];
    }

    let mut out = Vec::new();
    for (k, v) in entries {
        out.extend(k.encode_utf16());
        out.push('=' as u16);
        out.extend(v.encode_utf16());
        out.push(0);
    }
    out.push(0);
    out
}

#[cfg(windows)]
pub(super) unsafe fn read_raw_env_utf16(raw_env: *const core::ffi::c_void) -> Vec<u16> {
    if raw_env.is_null() {
        return vec![0u16, 0u16];
    }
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
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

#[cfg(windows)]
fn current_process_env_utf16() -> Vec<u16> {
    let mut out = Vec::new();
    for (k, v) in std::env::vars_os() {
        let ks = k.to_string_lossy();
        let vs = v.to_string_lossy();
        out.extend(ks.encode_utf16());
        out.push('=' as u16);
        out.extend(vs.encode_utf16());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

#[cfg(windows)]
fn unix_ms_and_iso_utc() -> (u64, String) {
    let dur = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let ms = dur.as_millis() as u64;
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    let iso = format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z");
    (ms, iso)
}

#[cfg(windows)]
fn append_supervisor_log_error(
    data_dir: &std::path::Path,
    ts_iso: &str,
    pid: u32,
    exit_code: u32,
    consecutive_crashes: u32,
    exe_str: &str,
    detail: &str,
) {
    use std::io::Write;
    let _ = crate::store::ensure_dir(data_dir);
    let log_path = data_dir.join("tetherly.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = writeln!(
            f,
            "{ts_iso} ERROR tetherly::supervisor: {detail} pid={pid} exit_code=0x{exit_code:08x} consecutive_crashes={consecutive_crashes} exe={exe_str}"
        );
    }
}

/// Self-contained Session-0 → Active Interactive Session supervisor for Windows `SYSTEM` tasks.
///
/// When `TetherlySystemLauncher` starts `tetherly.exe run` as `NT AUTHORITY\SYSTEM`, Task Scheduler
/// runs the process in non-interactive Session 0 (where Win32 low-level input hooks, clipboard,
/// tray icons, and SendInput cannot see the user's `winsta0\default` desktop).
///
/// If this process is `LocalSystem` AND currently in Session 0:
/// 1. Waits up to 120s for an active interactive user console session (`WTSGetActiveConsoleSessionId`
///    + `WTSQueryUserToken`), covering early boot before logon (`AtStartup`).
/// 2. Reads `LOCALAPPDATA` from that user's environment block so `--data-dir <LOCALAPPDATA>\tetherly`
///    is passed automatically unless `explicit_data_dir` was already provided.
/// 3. Duplicates the current `LocalSystem` primary token, sets `TokenSessionId` to the active console
///    session, injects `TETHERLY_SUPERVISED=1`, and launches `tetherly.exe` onto `winsta0\default`.
/// 4. Waits on the child process handle and handles exit codes:
///    - `0`: clean exit, supervisor exits 0.
///    - [`EXIT_HOT_RESTART`] (`75`): sleeps ~150ms, resets crash counter, re-resolves `current_exe()`,
///      and respawns immediately.
///    - Non-zero crash: persists `last_crash.json`, appends an `ERROR` line to `tetherly.log`, and
///      respawns with exponential backoff (stopping after `>= 10` rapid crashes within 120s).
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
        CreateProcessAsUserW, GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess,
        OpenProcessToken, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT,
        INFINITE, PROCESS_INFORMATION, STARTUPINFOW,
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

        let mut consecutive_crashes: u32 = 0;
        let mut rapid_window_start: Option<std::time::Instant> = None;

        loop {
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

            let effective_data_dir = explicit_data_dir
                .map(std::path::Path::to_path_buf)
                .or_else(|| inferred_data_dir.clone())
                .unwrap_or_else(crate::store::default_data_dir);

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
            let env_block = build_unicode_env_block(
                Some(&current_process_env_utf16()),
                &[(SUPERVISED_ENV_VAR, "1")],
            );
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            si.lpDesktop = desktop_w.as_mut_ptr();
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

            let spawn_started = std::time::Instant::now();
            let spawned = CreateProcessAsUserW(
                dup_token,
                exe_w.as_ptr(),
                cmd_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                env_block.as_ptr().cast(),
                std::ptr::null(),
                &si,
                &mut pi,
            );
            CloseHandle(dup_token);

            let (child_pid, exit_code, detail) = if spawned == 0 {
                (0u32, 1u32, "CreateProcessAsUserW failed")
            } else {
                let child_pid = pi.dwProcessId;
                let _ = WaitForSingleObject(pi.hProcess, INFINITE);
                let mut code: u32 = 1;
                let _ = GetExitCodeProcess(pi.hProcess, &mut code);
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                (child_pid, code, "supervised child exited abnormally")
            };

            if spawned != 0 && exit_code == 0 {
                return Some(0);
            }
            if spawned != 0 && exit_code == EXIT_HOT_RESTART as u32 {
                // Allow listening sockets and instance lock to finish tearing down before respawn.
                std::thread::sleep(std::time::Duration::from_millis(150));
                consecutive_crashes = 0;
                rapid_window_start = None;
                continue;
            }

            let run_duration = spawn_started.elapsed();
            if run_duration >= std::time::Duration::from_secs(60) {
                consecutive_crashes = 1;
                rapid_window_start = Some(std::time::Instant::now());
            } else {
                let window_expired = rapid_window_start
                    .map(|t| t.elapsed() > std::time::Duration::from_secs(120))
                    .unwrap_or(true);
                if window_expired {
                    consecutive_crashes = 1;
                    rapid_window_start = Some(std::time::Instant::now());
                } else {
                    consecutive_crashes = consecutive_crashes.saturating_add(1);
                }
            }

            let (ts_ms, ts_iso) = unix_ms_and_iso_utc();
            let record = LastCrashRecord {
                timestamp_ms: ts_ms,
                exit_code,
                exit_code_hex: format!("0x{exit_code:08x}"),
                consecutive_crashes,
                exe_path: exe_str.clone(),
            };
            let _ = save_last_crash(&effective_data_dir, &record);
            append_supervisor_log_error(
                &effective_data_dir,
                &ts_iso,
                child_pid,
                exit_code,
                consecutive_crashes,
                &exe_str,
                detail,
            );

            if consecutive_crashes >= 10 {
                append_supervisor_log_error(
                    &effective_data_dir,
                    &ts_iso,
                    child_pid,
                    exit_code,
                    consecutive_crashes,
                    &exe_str,
                    "crash loop threshold reached (>=10 rapid crashes within 120s); stopping supervisor",
                );
                return Some(exit_code as i32);
            }

            let backoff = crash_restart_backoff_ms(consecutive_crashes);
            std::thread::sleep(std::time::Duration::from_millis(backoff));
        }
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
        let have_env = CreateEnvironmentBlock(&mut raw_env, token, 0) != 0 && !raw_env.is_null();
        let env_block: Option<Vec<u16>> = if have_env {
            let base = read_raw_env_utf16(raw_env);
            DestroyEnvironmentBlock(raw_env);
            Some(build_unicode_env_block(Some(&base), extra_env))
        } else if !extra_env.is_empty() {
            Some(build_unicode_env_block(None, extra_env))
        } else {
            None
        };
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
        let have_env = CreateEnvironmentBlock(&mut raw_env, token, 0) != 0 && !raw_env.is_null();
        let env_block: Option<Vec<u16>> = if have_env {
            let base = read_raw_env_utf16(raw_env);
            DestroyEnvironmentBlock(raw_env);
            Some(build_unicode_env_block(Some(&base), &[]))
        } else {
            None
        };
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
            std::ptr::null(),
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

#[cfg(test)]
mod supervisor_tests {
    use super::*;

    fn decode_env_block(words: &[u16]) -> Vec<String> {
        let mut out = Vec::new();
        let mut start = 0usize;
        while start < words.len() {
            let rel = words[start..].iter().position(|&w| w == 0).unwrap();
            if rel == 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&words[start..start + rel]));
            start += rel + 1;
        }
        out
    }

    #[test]
    fn build_unicode_env_block_handles_empty_and_merges_sorted_case_insensitively() {
        let empty = build_unicode_env_block(None, &[]);
        assert_eq!(empty, vec![0u16, 0u16]);

        let base: Vec<u16> = "Z_KEY=1\0alpha=old\0=C:=C:\\work\0\0"
            .encode_utf16()
            .collect();
        let built = build_unicode_env_block(
            Some(&base),
            &[("ALPHA", "new"), ("TETHERLY_SUPERVISED", "1")],
        );
        assert!(built.ends_with(&[0u16, 0u16]));
        let entries = decode_env_block(&built);
        assert_eq!(
            entries,
            vec![
                "=C:=C:\\work".to_string(),
                "ALPHA=new".to_string(),
                "TETHERLY_SUPERVISED=1".to_string(),
                "Z_KEY=1".to_string(),
            ]
        );
    }

    #[test]
    fn crash_restart_backoff_matches_schedule() {
        assert_eq!(crash_restart_backoff_ms(0), 1_000);
        assert_eq!(crash_restart_backoff_ms(1), 1_000);
        assert_eq!(crash_restart_backoff_ms(2), 2_000);
        assert_eq!(crash_restart_backoff_ms(3), 5_000);
        assert_eq!(crash_restart_backoff_ms(4), 10_000);
        assert_eq!(crash_restart_backoff_ms(5), 30_000);
        assert_eq!(crash_restart_backoff_ms(9), 30_000);
    }

    #[test]
    fn last_crash_record_round_trips_and_dump_dir_is_scoped() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-crash-rec-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert_eq!(read_last_crash(&dir), None);
        assert_eq!(crash_dump_dir(&dir), dir.join("crashes"));

        let rec = LastCrashRecord {
            timestamp_ms: 1_765_180_000_000,
            exit_code: 0xc000_0374,
            exit_code_hex: "0xc0000374".into(),
            consecutive_crashes: 3,
            exe_path: r"C:\Program Files\Tetherly\tetherly.exe".into(),
        };
        save_last_crash(&dir, &rec).unwrap();
        assert_eq!(read_last_crash(&dir), Some(rec));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
