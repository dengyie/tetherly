// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Daemon logging: one tracing pipeline into the rotating `tetherly.log`,
//! a runtime-reloadable filter, a panic hook, and log tailing for the API.
//!
//! Before v0.2.49 the `[takeover]` / `[cursor]` diagnostics went through
//! `eprintln!`, which a daemon never sees (Windows release builds call
//! `FreeConsole`; launchd points stderr at /dev/null), panics vanished
//! without a trace, the filter was fixed at start-up, and reading the log on
//! home-win took an ssh + PowerShell round trip. Everything now lands in the
//! one file, `POST /api/log/level` raises verbosity live (optionally for a
//! bounded time), and `GET /api/log/tail` reads it back over the API.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{reload, EnvFilter, Registry};

use crate::logsink::{LogSink, RotatingFile, LOG_FILE_CAP};

/// Filter used when `RUST_LOG` is unset. Dependencies at `warn` so their
/// real problems surface; mdns-sd is silenced because it logs ERROR
/// "Cannot find valid addrs for TYPE_SRV" continuously on IPv6-only and
/// TUN interfaces (interface-enumeration noise, not a discovery failure).
pub const DEFAULT_FILTER: &str =
    "warn,tetherly=info,tetherly_node=info,tetherly_core=info,tetherly_net=info,mdns_sd=off";

/// Most lines one tail request returns.
pub const TAIL_MAX_LINES: usize = 2000;
/// Bytes scanned backwards per log generation by one tail request.
pub const TAIL_SCAN_BYTES: u64 = 4 * 1024 * 1024;
/// Longest temporary filter override (`revert_after_secs`).
pub const MAX_REVERT_SECS: u64 = 24 * 3600;

type FilterHandle = reload::Handle<EnvFilter, Registry>;

/// Runtime control over the active filter. Separate from the global so it
/// can be exercised in tests against a locally scoped subscriber.
pub struct LogControl {
    handle: FilterHandle,
    baseline: String,
    current: Mutex<String>,
    /// Bumped on every change; a pending revert only fires if nothing
    /// changed the filter after it was scheduled.
    generation: AtomicU64,
    revert_deadline_ms: AtomicU64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LogStatus {
    pub path: Option<String>,
    pub size_bytes: u64,
    pub rotated_size_bytes: u64,
    pub cap_bytes: u64,
    pub filter: String,
    pub baseline_filter: String,
    /// Unix ms at which a temporary override reverts to the baseline.
    pub revert_at_ms: Option<u64>,
}

impl LogControl {
    pub fn new(handle: FilterHandle, baseline: String) -> Self {
        Self {
            handle,
            current: Mutex::new(baseline.clone()),
            baseline,
            generation: AtomicU64::new(0),
            revert_deadline_ms: AtomicU64::new(0),
        }
    }

    pub fn current(&self) -> String {
        self.current.lock().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn baseline(&self) -> &str {
        &self.baseline
    }

    pub fn revert_at_ms(&self) -> Option<u64> {
        match self.revert_deadline_ms.load(Ordering::SeqCst) {
            0 => None,
            ms => Some(ms),
        }
    }

    /// Install `spec` as the active filter. Returns the generation of this
    /// change, used to tie a scheduled revert to it.
    pub fn set(&self, spec: &str) -> Result<u64, String> {
        let filter = parse_filter(spec)?;
        self.handle
            .reload(filter)
            .map_err(|e| format!("filter reload failed: {e}"))?;
        if let Ok(mut c) = self.current.lock() {
            *c = spec.trim().to_string();
        }
        self.revert_deadline_ms.store(0, Ordering::SeqCst);
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::warn!(filter = spec.trim(), generation, "log filter changed");
        Ok(generation)
    }

    pub fn reset(&self) -> Result<u64, String> {
        let baseline = self.baseline.clone();
        self.set(&baseline)
    }

    /// Record that `generation` reverts at `deadline_ms` (status only).
    pub fn note_revert(&self, generation: u64, deadline_ms: u64) {
        if self.generation.load(Ordering::SeqCst) == generation {
            self.revert_deadline_ms.store(deadline_ms, Ordering::SeqCst);
        }
    }

    /// Revert to the baseline only if `generation` is still the latest
    /// change. Returns whether it reverted.
    pub fn revert_if_current(&self, generation: u64) -> bool {
        if self.generation.load(Ordering::SeqCst) != generation {
            return false;
        }
        self.reset().is_ok()
    }
}

/// Validate a filter spec (`RUST_LOG` syntax). Rejects empty input and any
/// directive EnvFilter cannot parse, instead of silently ignoring it.
pub fn parse_filter(spec: &str) -> Result<EnvFilter, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("empty filter".into());
    }
    if spec.len() > 1024 {
        return Err("filter too long".into());
    }
    EnvFilter::builder()
        .parse(spec)
        .map_err(|e| format!("invalid filter: {e}"))
}

/// The start-up filter: `RUST_LOG` when set and valid, else [`DEFAULT_FILTER`].
pub fn baseline_filter_spec(rust_log: Option<&str>) -> String {
    match rust_log.map(str::trim) {
        Some(s) if !s.is_empty() && parse_filter(s).is_ok() => s.to_string(),
        _ => DEFAULT_FILTER.to_string(),
    }
}

static CONTROL: OnceLock<LogControl> = OnceLock::new();
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static LOG_SINK: OnceLock<LogSink> = OnceLock::new();

/// Global control, present once [`init`] ran (absent in tests and in
/// library embeddings such as Android).
pub fn control() -> Option<&'static LogControl> {
    CONTROL.get()
}

pub fn log_path() -> Option<&'static Path> {
    LOG_PATH.get().map(PathBuf::as_path)
}

/// Install the global subscriber writing to `<data_dir>/tetherly.log`
/// (plus stdout when `mirror` says so) and the panic hook.
pub fn init(data_dir: &Path, stdout_tty: bool) {
    let path = data_dir.join("tetherly.log");
    let log_file = RotatingFile::open(&path, LOG_FILE_CAP).ok();
    if log_file.is_some() {
        let _ = LOG_PATH.set(path);
    }
    let mirror = crate::logsink::mirror_stdout(log_file.is_some(), stdout_tty);
    let sink = LogSink::new(log_file, mirror);
    let _ = LOG_SINK.set(sink.clone());

    let baseline = baseline_filter_spec(std::env::var("RUST_LOG").ok().as_deref());
    let filter = parse_filter(&baseline).unwrap_or_else(|_| EnvFilter::new("info"));
    let (filter_layer, handle) = reload::Layer::new(filter);
    let fmt_layer = tracing_subscriber::fmt::layer()
        // Colour codes only for a human terminal; the file stays greppable.
        .with_ansi(stdout_tty)
        .with_thread_names(true)
        .with_writer(move || sink.clone());
    let _ = tracing_subscriber::registry()
        .with(filter_layer)
        .with(fmt_layer)
        .try_init();
    let _ = CONTROL.set(LogControl::new(handle, baseline));
    install_panic_hook();
}

/// Log every panic (thread, location, payload, backtrace) through tracing
/// before the default hook runs, so daemon panics reach `tetherly.log`.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        crate::platform::restore_system_cursor_if_hidden();
        let thread = std::thread::current();
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".into());
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(
            target: "tetherly::panic",
            thread = thread.name().unwrap_or("<unnamed>"),
            location = %location,
            payload = %panic_payload_text(info.payload()),
            "panic\n{backtrace}"
        );
        if let Some(sink) = LOG_SINK.get() {
            let mut s = sink.clone();
            let _ = io::Write::flush(&mut s);
        }
        previous(info);
    }));
}

/// Remove older `*.dmp` files in `dir`, retaining at most `keep_newest`.
pub fn prune_old_crash_dumps(dir: &Path, keep_newest: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dumps: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            let is_dmp = p
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dmp"));
            if !is_dmp {
                return None;
            }
            let modified = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().or_else(|_| m.created()).ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, p))
        })
        .collect();
    if dumps.len() <= keep_newest {
        return;
    }
    dumps.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, path) in dumps.into_iter().skip(keep_newest) {
        let _ = std::fs::remove_file(path);
    }
}

/// Install an unhandled-exception minidump handler on Windows (writes up to 5
/// newest `*.dmp` files into `crash_dump_dir(data_dir)` via dynamically loaded
/// `dbghelp.dll!MiniDumpWriteDump`). No-op on non-Windows targets.
pub fn install_crash_dump_handler(data_dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

        static CRASH_DUMP_DIR: OnceLock<PathBuf> = OnceLock::new();
        let dir = crate::platform::crash_dump_dir(data_dir);
        let _ = std::fs::create_dir_all(&dir);
        let _ = CRASH_DUMP_DIR.set(dir);

        #[repr(C)]
        struct MinidumpExceptionInformation {
            thread_id: u32,
            exception_pointers: *const core::ffi::c_void,
            client_pointers: i32,
        }

        type MiniDumpWriteDumpFn = unsafe extern "system" fn(
            h_process: *mut core::ffi::c_void,
            process_id: u32,
            h_file: *mut core::ffi::c_void,
            dump_type: u32,
            exception_param: *const MinidumpExceptionInformation,
            user_stream_param: *const core::ffi::c_void,
            callback_param: *const core::ffi::c_void,
        ) -> i32;

        #[link(name = "kernel32")]
        extern "system" {
            fn SetUnhandledExceptionFilter(
                lpTopLevelExceptionFilter: Option<
                    unsafe extern "system" fn(*const core::ffi::c_void) -> i32,
                >,
            ) -> *mut core::ffi::c_void;
            fn LoadLibraryW(lpLibFileName: *const u16) -> *mut core::ffi::c_void;
            fn GetProcAddress(
                hModule: *mut core::ffi::c_void,
                lpProcName: *const u8,
            ) -> *mut core::ffi::c_void;
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn GetCurrentProcessId() -> u32;
            fn GetCurrentThreadId() -> u32;
        }

        unsafe extern "system" fn exception_filter(
            exception_pointers: *const core::ffi::c_void,
        ) -> i32 {
            const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
            const MINI_DUMP_NORMAL: u32 = 0x0000_0000;
            static IN_HANDLER: AtomicBool = AtomicBool::new(false);
            if IN_HANDLER.swap(true, AtomicOrdering::SeqCst) {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            if let Some(dir) = CRASH_DUMP_DIR.get() {
                let _ = std::fs::create_dir_all(dir);
                prune_old_crash_dumps(dir, 4);
                let ts_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let pid = GetCurrentProcessId();
                let dump_path = dir.join(format!("crash-{ts_ms}-pid{pid}.dmp"));
                if let Ok(file) = std::fs::File::create(&dump_path) {
                    let dbghelp_w: Vec<u16> = "dbghelp.dll\0".encode_utf16().collect();
                    let hmod = LoadLibraryW(dbghelp_w.as_ptr());
                    if !hmod.is_null() {
                        let proc = GetProcAddress(hmod, c"MiniDumpWriteDump".as_ptr().cast());
                        if !proc.is_null() {
                            let mini_dump_write_dump: MiniDumpWriteDumpFn =
                                std::mem::transmute(proc);
                            let mei = MinidumpExceptionInformation {
                                thread_id: GetCurrentThreadId(),
                                exception_pointers,
                                client_pointers: 0,
                            };
                            let _ = mini_dump_write_dump(
                                GetCurrentProcess(),
                                pid,
                                file.as_raw_handle(),
                                MINI_DUMP_NORMAL,
                                &mei,
                                std::ptr::null(),
                                std::ptr::null(),
                            );
                        }
                    }
                }
            }
            EXCEPTION_CONTINUE_SEARCH
        }

        unsafe {
            SetUnhandledExceptionFilter(Some(exception_filter));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = data_dir;
    }
}

/// Human text of a panic payload (`&str` / `String`, else a placeholder).
pub fn panic_payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".into()
    }
}

/// Current status for `GET /api/log`.
pub fn status() -> LogStatus {
    let path = log_path();
    let size = |p: Option<PathBuf>| {
        p.and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0)
    };
    let ctl = control();
    LogStatus {
        path: path.map(|p| p.display().to_string()),
        size_bytes: size(path.map(Path::to_path_buf)),
        rotated_size_bytes: size(path.map(rotated_path)),
        cap_bytes: LOG_FILE_CAP,
        filter: ctl.map(LogControl::current).unwrap_or_default(),
        baseline_filter: ctl.map(|c| c.baseline().to_string()).unwrap_or_default(),
        revert_at_ms: ctl.and_then(LogControl::revert_at_ms),
    }
}

pub fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

/// Query for [`tail`].
#[derive(Debug, Clone, Default)]
pub struct TailQuery {
    pub lines: usize,
    /// Case-insensitive substring every returned line must contain.
    pub grep: Option<String>,
    /// Minimum level (`error|warn|info|debug|trace`).
    pub min_level: Option<tracing::Level>,
}

/// Last `q.lines` matching lines of the log at `path`, oldest first,
/// continuing into the rotated `<path>.1` generation when the current file
/// has too few. Each generation is scanned at most [`TAIL_SCAN_BYTES`] back.
pub fn tail(path: &Path, q: &TailQuery) -> io::Result<Vec<String>> {
    let want = q.lines.clamp(1, TAIL_MAX_LINES);
    let needle = q.grep.as_deref().map(str::to_lowercase);
    let mut out: Vec<String> = Vec::new();
    for generation in [path.to_path_buf(), rotated_path(path)] {
        let text = match read_tail_bytes(&generation, TAIL_SCAN_BYTES) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        // Forward pass: strip ANSI (pre-v0.2.44 files were coloured) and
        // give continuation lines the level of the record they continue.
        // A continuation before any record in the window has no known
        // parent and passes.
        let mut record_level: Option<tracing::Level> = None;
        let lines: Vec<(String, Option<tracing::Level>)> = text
            .lines()
            .filter(|l| !l.is_empty())
            .map(|raw| {
                let clean = strip_ansi(raw);
                if let Some(l) = line_level(&clean) {
                    record_level = Some(l);
                }
                (clean, record_level)
            })
            .collect();
        let keep = |line: &str, level: Option<tracing::Level>| {
            needle
                .as_deref()
                .is_none_or(|n| line.to_lowercase().contains(n))
                && q.min_level.is_none_or(|min| level.is_none_or(|l| l <= min))
        };
        let mut matched: Vec<String> = lines
            .into_iter()
            .rev()
            .filter(|(l, lvl)| keep(l, *lvl))
            .take(want - out.len())
            .map(|(l, _)| l)
            .collect();
        matched.reverse();
        matched.extend(out);
        out = matched;
        if out.len() >= want {
            break;
        }
    }
    Ok(out)
}

/// Remove ANSI CSI escape sequences (`ESC [ … final-byte`), e.g. the colour
/// codes older tetherly builds wrote into the file log.
pub fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Level of a formatted tracing line (`<ts>  INFO target: msg`); `None` for
/// continuation lines (backtraces, multi-line messages), which inherit the
/// level of the record they continue in [`tail`].
pub fn line_level(line: &str) -> Option<tracing::Level> {
    line.split_whitespace().nth(1).and_then(|tok| match tok {
        "ERROR" => Some(tracing::Level::ERROR),
        "WARN" => Some(tracing::Level::WARN),
        "INFO" => Some(tracing::Level::INFO),
        "DEBUG" => Some(tracing::Level::DEBUG),
        "TRACE" => Some(tracing::Level::TRACE),
        _ => None,
    })
}

pub fn parse_level(s: &str) -> Option<tracing::Level> {
    s.trim().parse().ok()
}

/// Up to `max` trailing bytes of `path` as text, starting at a line
/// boundary when the read began mid-file.
fn read_tail_bytes(path: &Path, max: u64) -> io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut buf)?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        match text.find('\n') {
            Some(i) => {
                text.drain(..=i);
            }
            None => text.clear(),
        }
    }
    Ok(text)
}

/// Apply `spec` now and, with `revert_after`, schedule the return to the
/// baseline on a detached thread (no runtime needed). A later change
/// cancels the pending revert.
pub fn set_filter_with_revert(
    ctl: &'static LogControl,
    spec: &str,
    revert_after: Option<Duration>,
    now_ms: u64,
) -> Result<(), String> {
    let generation = ctl.set(spec)?;
    if let Some(after) = revert_after {
        let after = after.min(Duration::from_secs(MAX_REVERT_SECS));
        ctl.note_revert(generation, now_ms.saturating_add(after.as_millis() as u64));
        std::thread::Builder::new()
            .name("log-filter-revert".into())
            .spawn(move || {
                std::thread::sleep(after);
                if ctl.revert_if_current(generation) {
                    tracing::warn!(generation, "log filter reverted to baseline");
                }
            })
            .map_err(|e| format!("revert thread: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Arc;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "tetherly-logging-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_lines(path: &Path, lines: &[&str]) {
        let mut f = std::fs::File::create(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    #[test]
    fn tail_returns_last_lines_oldest_first() {
        let d = tmpdir("tail");
        let p = d.join("tetherly.log");
        let lines: Vec<String> = (0..50)
            .map(|i| format!("2026-11-14T00:00:{i:02}Z  INFO tetherly_node: line {i}"))
            .collect();
        write_lines(&p, &lines.iter().map(String::as_str).collect::<Vec<_>>());
        let got = tail(
            &p,
            &TailQuery {
                lines: 3,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(got, lines[47..].to_vec());
    }

    #[test]
    fn tail_filters_by_grep_and_level() {
        let d = tmpdir("grep");
        let p = d.join("tetherly.log");
        write_lines(
            &p,
            &[
                "t0  INFO tetherly_node::runtime::input: crossing fired",
                "t1  WARN tetherly_node::runtime::input: Crossing lost",
                "t2 DEBUG tetherly_node::runtime::input: crossing detail",
                "t3 ERROR tetherly_node::lan: dial failed",
            ],
        );
        let grep = tail(
            &p,
            &TailQuery {
                lines: 10,
                grep: Some("CROSSING".into()),
                min_level: None,
            },
        )
        .unwrap();
        assert_eq!(grep.len(), 3, "{grep:?}");
        let warn_up = tail(
            &p,
            &TailQuery {
                lines: 10,
                grep: None,
                min_level: Some(tracing::Level::WARN),
            },
        )
        .unwrap();
        assert_eq!(
            warn_up,
            vec![
                "t1  WARN tetherly_node::runtime::input: Crossing lost".to_string(),
                "t3 ERROR tetherly_node::lan: dial failed".to_string(),
            ]
        );
    }

    /// v0.2.50 (production 2026-11-15): the Windows log still holds
    /// pre-v0.2.44 lines written with ANSI colour codes. Their level column
    /// did not parse, so `level=warn` returned stale INFO lines as
    /// "continuations". ANSI is stripped before parsing and from the output.
    #[test]
    fn tail_level_filter_sees_through_ansi_colour_codes() {
        let d = tmpdir("ansi");
        let p = d.join("tetherly.log");
        write_lines(
            &p,
            &[
                "\u{1b}[2mt0\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mx\u{1b}[0m: noisy",
                "\u{1b}[2mt1\u{1b}[0m \u{1b}[33m WARN\u{1b}[0m \u{1b}[2mx\u{1b}[0m: real",
            ],
        );
        let got = tail(
            &p,
            &TailQuery {
                lines: 10,
                min_level: Some(tracing::Level::WARN),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(got, vec!["t1  WARN x: real".to_string()]);
    }

    /// Continuation lines (backtraces, multi-line messages) inherit the
    /// level of the record they continue instead of always passing.
    #[test]
    fn tail_continuation_lines_follow_their_record_level() {
        let d = tmpdir("continuation");
        let p = d.join("tetherly.log");
        write_lines(
            &p,
            &[
                "t0  INFO x: chatty",
                "   detail of info",
                "t1 ERROR tetherly::panic: panic",
                "   0: frame",
            ],
        );
        let got = tail(
            &p,
            &TailQuery {
                lines: 10,
                min_level: Some(tracing::Level::WARN),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            got,
            vec![
                "t1 ERROR tetherly::panic: panic".to_string(),
                "   0: frame".to_string()
            ]
        );
    }

    #[test]
    fn tail_continues_into_rotated_generation() {
        let d = tmpdir("rotated");
        let p = d.join("tetherly.log");
        write_lines(&rotated_path(&p), &["old 1", "old 2"]);
        write_lines(&p, &["new 1"]);
        let got = tail(
            &p,
            &TailQuery {
                lines: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(got, vec!["old 2".to_string(), "new 1".to_string()]);
    }

    #[test]
    fn tail_of_missing_log_is_empty() {
        let d = tmpdir("missing");
        assert!(tail(
            &d.join("none.log"),
            &TailQuery {
                lines: 5,
                ..Default::default()
            }
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn read_tail_bytes_starts_at_a_line_boundary() {
        let d = tmpdir("boundary");
        let p = d.join("tetherly.log");
        write_lines(&p, &["aaaaaaaaaa", "bbbb", "cccc"]);
        // 12 bytes back lands inside "aaaa…"; the partial line is dropped.
        assert_eq!(read_tail_bytes(&p, 12).unwrap(), "bbbb\ncccc\n");
    }

    #[test]
    fn filter_validation_rejects_garbage_and_accepts_rust_log_syntax() {
        assert!(parse_filter("").is_err());
        assert!(parse_filter("tetherly=loud").is_err());
        assert!(parse_filter("debug").is_ok());
        assert!(parse_filter("warn,tetherly_node::runtime::input=trace").is_ok());
        assert!(parse_filter(DEFAULT_FILTER).is_ok());
        assert_eq!(baseline_filter_spec(None), DEFAULT_FILTER);
        assert_eq!(baseline_filter_spec(Some("tetherly=loud")), DEFAULT_FILTER);
        assert_eq!(baseline_filter_spec(Some(" debug ")), "debug");
    }

    #[test]
    fn line_level_reads_the_fmt_level_column() {
        assert_eq!(line_level("2026 ERROR x: y"), Some(tracing::Level::ERROR));
        assert_eq!(line_level("2026  INFO x: y"), Some(tracing::Level::INFO));
        assert_eq!(line_level("   0: std::backtrace"), None);
    }

    #[test]
    fn panic_payload_text_handles_str_and_string() {
        let s: Box<dyn std::any::Any + Send> = Box::new("boom");
        assert_eq!(panic_payload_text(s.as_ref()), "boom");
        let s: Box<dyn std::any::Any + Send> = Box::new(String::from("bang"));
        assert_eq!(panic_payload_text(s.as_ref()), "bang");
        let s: Box<dyn std::any::Any + Send> = Box::new(7u8);
        assert_eq!(panic_payload_text(s.as_ref()), "<non-string panic payload>");
    }

    /// Counts events that pass the filter.
    struct Count(Arc<AtomicU64>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Count {
        fn on_event(&self, _e: &tracing::Event<'_>, _c: tracing_subscriber::layer::Context<'_, S>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn control_reloads_filter_live_and_stale_revert_is_ignored() {
        let (layer, handle) = reload::Layer::new(parse_filter("info").unwrap());
        let seen = Arc::new(AtomicU64::new(0));
        let subscriber = tracing_subscriber::registry()
            .with(layer)
            .with(Count(seen.clone()));
        let ctl = LogControl::new(handle, "info".into());
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!("hidden at info");
            assert_eq!(seen.load(Ordering::SeqCst), 0);

            let g1 = ctl.set("debug").unwrap();
            let after_set = seen.load(Ordering::SeqCst); // the change itself logs
            tracing::debug!("visible at debug");
            assert_eq!(seen.load(Ordering::SeqCst), after_set + 1);
            assert_eq!(ctl.current(), "debug");

            ctl.note_revert(g1, 123);
            assert_eq!(ctl.revert_at_ms(), Some(123));
            let g2 = ctl.set("trace").unwrap();
            assert_eq!(ctl.revert_at_ms(), None, "a new change clears the revert");
            assert!(!ctl.revert_if_current(g1), "stale revert must not undo g2");
            assert_eq!(ctl.current(), "trace");
            assert!(ctl.revert_if_current(g2));
            assert_eq!(ctl.current(), "info");

            let before = seen.load(Ordering::SeqCst);
            tracing::debug!("hidden again");
            assert_eq!(seen.load(Ordering::SeqCst), before);
            assert!(ctl.set("tetherly=loud").is_err());
            assert_eq!(ctl.current(), "info", "a rejected spec changes nothing");
        });
    }

    #[test]
    fn prune_old_crash_dumps_retains_newest_entries() {
        let d = tmpdir("prune-dumps");
        for i in 0..7 {
            let p = d.join(format!("crash-{i}.dmp"));
            std::fs::write(&p, b"dmp").unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        std::fs::write(d.join("keep.txt"), b"not a dump").unwrap();
        prune_old_crash_dumps(&d, 5);
        let remaining_dmps: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("dmp"))
            .collect();
        assert_eq!(remaining_dmps.len(), 5);
        assert!(d.join("keep.txt").is_file());
        let _ = std::fs::remove_dir_all(&d);
    }
}
