// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

// ---------------------------------------------------------------------------
// System & Process Metrics Telemetry Probing (SysProbe)
// ---------------------------------------------------------------------------

/// Point-in-time process resource consumption sample.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessSample {
    pub rss_bytes: u64,
    pub virt_bytes: u64,
    pub thread_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_fds: Option<u32>,
    pub cpu_time_ms: u64,
}

/// Point-in-time host hardware resource sample.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HostSample {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_memory_bytes: Option<u64>,
}

/// Abstract system and process resource telemetry probe.
pub trait SysProbe: Send + Sync {
    /// Sample resource consumption of the specified process.
    fn sample_process(&self, pid: u32) -> Result<ProcessSample, CoreError>;

    /// Sample host hardware statistics (such as total physical RAM).
    fn sample_host(&self) -> Result<HostSample, CoreError>;
}

/// In-memory mock system telemetry probe for deterministic testing and CI.
#[derive(Clone, Default)]
pub struct MemorySysProbe {
    process_sample: Arc<Mutex<ProcessSample>>,
    host_sample: Arc<Mutex<HostSample>>,
}

impl MemorySysProbe {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_samples(process: ProcessSample, host: HostSample) -> Self {
        Self {
            process_sample: Arc::new(Mutex::new(process)),
            host_sample: Arc::new(Mutex::new(host)),
        }
    }

    pub fn set_process(&self, process: ProcessSample) {
        *self.process_sample.lock().expect("sys probe") = process;
    }

    pub fn set_host(&self, host: HostSample) {
        *self.host_sample.lock().expect("sys probe") = host;
    }
}

impl SysProbe for MemorySysProbe {
    fn sample_process(&self, _pid: u32) -> Result<ProcessSample, CoreError> {
        Ok(self.process_sample.lock().expect("sys probe").clone())
    }

    fn sample_host(&self) -> Result<HostSample, CoreError> {
        Ok(self.host_sample.lock().expect("sys probe").clone())
    }
}

/// Live platform telemetry probe reading OS task statistics and kernel counters.
#[derive(Clone, Copy, Default)]
pub struct PlatformSysProbe;

impl SysProbe for PlatformSysProbe {
    fn sample_process(&self, _pid: u32) -> Result<ProcessSample, CoreError> {
        let mut sample = ProcessSample::default();

        #[cfg(unix)]
        {
            unsafe {
                let mut rusage = std::mem::zeroed::<libc::rusage>();
                if libc::getrusage(libc::RUSAGE_SELF, &mut rusage) == 0 {
                    let u_ms = (rusage.ru_utime.tv_sec as u64)
                        .saturating_mul(1000)
                        .saturating_add((rusage.ru_utime.tv_usec as u64) / 1000);
                    let s_ms = (rusage.ru_stime.tv_sec as u64)
                        .saturating_mul(1000)
                        .saturating_add((rusage.ru_stime.tv_usec as u64) / 1000);
                    sample.cpu_time_ms = u_ms.saturating_add(s_ms);

                    #[cfg(target_os = "macos")]
                    {
                        sample.rss_bytes = rusage.ru_maxrss as u64;
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        sample.rss_bytes = (rusage.ru_maxrss as u64).saturating_mul(1024);
                    }
                }
            }

            #[cfg(target_os = "macos")]
            #[allow(deprecated)]
            unsafe {
                let mut info = std::mem::zeroed::<libc::mach_task_basic_info>();
                let mut count = (std::mem::size_of::<libc::mach_task_basic_info>()
                    / std::mem::size_of::<libc::natural_t>())
                    as libc::mach_msg_type_number_t;
                if libc::task_info(
                    libc::mach_task_self(),
                    libc::MACH_TASK_BASIC_INFO,
                    &mut info as *mut _ as *mut libc::integer_t,
                    &mut count,
                ) == libc::KERN_SUCCESS
                {
                    sample.rss_bytes = info.resident_size;
                    sample.virt_bytes = info.virtual_size;
                }

                extern "C" {
                    fn mach_port_deallocate(
                        task: libc::mach_port_t,
                        name: libc::mach_port_t,
                    ) -> libc::kern_return_t;
                }

                let mut thread_list: libc::thread_act_array_t = std::ptr::null_mut();
                let mut thread_count_mach: libc::mach_msg_type_number_t = 0;
                if libc::task_threads(
                    libc::mach_task_self(),
                    &mut thread_list,
                    &mut thread_count_mach,
                ) == libc::KERN_SUCCESS
                {
                    sample.thread_count = thread_count_mach as u32;
                    for i in 0..thread_count_mach as usize {
                        mach_port_deallocate(libc::mach_task_self(), *thread_list.add(i));
                    }
                    libc::vm_deallocate(
                        libc::mach_task_self(),
                        thread_list as libc::vm_address_t,
                        (thread_count_mach as usize * std::mem::size_of::<libc::thread_act_t>())
                            as libc::vm_size_t,
                    );
                }
            }

            #[cfg(all(unix, not(target_os = "macos")))]
            {
                if let Ok(content) = std::fs::read_to_string("/proc/self/statm") {
                    let mut parts = content.split_whitespace();
                    if let (Some(v_pages), Some(r_pages)) = (parts.next(), parts.next()) {
                        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
                        let page_size = if page_size > 0 {
                            page_size as u64
                        } else {
                            4096
                        };
                        if let Ok(v) = v_pages.parse::<u64>() {
                            sample.virt_bytes = v.saturating_mul(page_size);
                        }
                        if let Ok(r) = r_pages.parse::<u64>() {
                            sample.rss_bytes = r.saturating_mul(page_size);
                        }
                    }
                }
                if let Ok(content) = std::fs::read_to_string("/proc/self/status") {
                    for line in content.lines() {
                        if let Some(rest) = line.strip_prefix("Threads:") {
                            if let Ok(tc) = rest.trim().parse::<u32>() {
                                sample.thread_count = tc;
                            }
                        }
                    }
                }
            }

            sample.open_fds = std::fs::read_dir("/dev/fd")
                .or_else(|_| std::fs::read_dir("/proc/self/fd"))
                .ok()
                .map(|entries| entries.filter_map(Result::ok).count() as u32);
        }

        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::System::Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD,
                THREADENTRY32,
            };
            use windows_sys::Win32::System::ProcessStatus::{
                GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
            };
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

            // SAFETY: every out-pointer below is an initialized stack local of
            // the matching Win32 type; handles are the current-process pseudo
            // handle (never closed) or a snapshot handle we close ourselves.
            unsafe {
                let mut counters = PROCESS_MEMORY_COUNTERS {
                    cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                    ..std::mem::zeroed()
                };
                if GetProcessMemoryInfo(
                    GetCurrentProcess(),
                    &mut counters,
                    std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ) != 0
                {
                    sample.rss_bytes = counters.WorkingSetSize as u64;
                }

                let (mut creation, mut exit, mut kernel, mut user) = (
                    std::mem::zeroed::<FILETIME>(),
                    std::mem::zeroed::<FILETIME>(),
                    std::mem::zeroed::<FILETIME>(),
                    std::mem::zeroed::<FILETIME>(),
                );
                if GetProcessTimes(
                    GetCurrentProcess(),
                    &mut creation,
                    &mut exit,
                    &mut kernel,
                    &mut user,
                ) != 0
                {
                    let ticks =
                        |t: FILETIME| (t.dwLowDateTime as u64) | ((t.dwHighDateTime as u64) << 32);
                    // FILETIME units are 100-ns ticks.
                    sample.cpu_time_ms = ticks(kernel).saturating_add(ticks(user)) / 10_000;
                }

                let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
                if snap != INVALID_HANDLE_VALUE {
                    let pid = std::process::id();
                    let mut entry = THREADENTRY32 {
                        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
                        ..std::mem::zeroed()
                    };
                    let mut threads = 0u32;
                    if Thread32First(snap, &mut entry) != 0 {
                        loop {
                            if entry.th32OwnerProcessID == pid {
                                threads = threads.saturating_add(1);
                            }
                            if Thread32Next(snap, &mut entry) == 0 {
                                break;
                            }
                        }
                    }
                    if threads > 0 {
                        sample.thread_count = threads;
                    }
                    CloseHandle(snap);
                }
            }
        }

        if sample.thread_count == 0 {
            sample.thread_count = 1;
        }

        Ok(sample)
    }

    fn sample_host(&self) -> Result<HostSample, CoreError> {
        #[cfg(unix)]
        let total_memory_bytes = unsafe {
            let pages = libc::sysconf(libc::_SC_PHYS_PAGES);
            let page_size = libc::sysconf(libc::_SC_PAGESIZE);
            (pages > 0 && page_size > 0).then(|| (pages as u64).saturating_mul(page_size as u64))
        };
        #[cfg(windows)]
        let total_memory_bytes = {
            use windows_sys::Win32::System::SystemInformation::{
                GlobalMemoryStatusEx, MEMORYSTATUSEX,
            };
            // SAFETY: `zeroed` builds a valid all-zero MEMORYSTATUSEX and the
            // out-pointer we hand over is correctly sized (dwLength preset).
            unsafe {
                let mut status = MEMORYSTATUSEX {
                    dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                    ..std::mem::zeroed()
                };
                (GlobalMemoryStatusEx(&mut status) != 0).then_some(status.ullTotalPhys)
            }
        };
        #[cfg(not(any(unix, windows)))]
        let total_memory_bytes: Option<u64> = None;

        Ok(HostSample { total_memory_bytes })
    }
}

/// Spawn the remote-session viewer window (ADR-138 §2.6 step 5). AppKit
/// windows must live in the `tetherly-viewer` subprocess (installed next to
/// this binary); a headless host has no viewer and reports honestly — the
/// session still works wire-side without it.
/// Spawn the remote-session viewer window (ADR-138 §2.6 step 5). AppKit
/// windows must live in the `tetherly-viewer` subprocess (installed next to
/// this binary); a headless host has no viewer and reports honestly — the
/// session still works wire-side without it.
///
/// A viewer that exits immediately (not installed, or a stale binary that
/// does not understand `--remote-session`) is reported as absent instead of
/// returning a PID for a process that is already gone; a long-lived viewer
/// is handed to a reaper thread so the daemon never accumulates zombies.
#[cfg(target_os = "macos")]
pub fn spawn_remote_session_viewer() -> Result<u32, tetherly_core::CoreError> {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("tetherly-viewer")))
        .unwrap_or_else(|| std::path::PathBuf::from("tetherly-viewer"));
    let mut child = std::process::Command::new(exe)
        .arg("--remote-session")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| {
            tetherly_core::CoreError::ScreenRefused(format!(
                "spawning tetherly-viewer failed ({e}); macOS session viewer needs the AppKit subprocess"
            ))
        })?;
    let pid = child.id();
    // Give the subprocess a moment to fail fast, then report honestly: a
    // viewer that already exited must not be advertised as a live window.
    std::thread::sleep(std::time::Duration::from_millis(400));
    if let Ok(Some(status)) = child.try_wait() {
        return Err(tetherly_core::CoreError::ScreenRefused(format!(
            "tetherly-viewer exited immediately (status: {status}); session viewer window unavailable — session continues wire-side only"
        )));
    }
    // Still alive: detach with a reaper so the exit is collected (no zombie)
    // once the operator closes the window.
    std::thread::Builder::new()
        .name("session-viewer-reap".into())
        .spawn(move || {
            let _ = child.wait();
        })
        .ok();
    Ok(pid)
}

#[cfg(not(target_os = "macos"))]
pub fn spawn_remote_session_viewer() -> Result<u32, tetherly_core::CoreError> {
    Err(tetherly_core::CoreError::ScreenRefused(
        "no session viewer on this platform; session continues wire-side only".into(),
    ))
}
