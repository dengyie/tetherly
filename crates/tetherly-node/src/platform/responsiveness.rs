// SPDX-License-Identifier: Apache-2.0 OR MIT

// Win32 priority-class values (winbase.h), spelled out so the pure ordering
// helper below compiles and is tested on every platform.
pub const WIN_IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
pub const WIN_BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
pub const WIN_NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
pub const WIN_ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
pub const WIN_HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;
pub const WIN_REALTIME_PRIORITY_CLASS: u32 = 0x0000_0100;

/// Resident working-set floor (hard minimum) for the daemon: keeps the
/// rarely-run takeover/crossing path from being trimmed out between stints.
pub const DAEMON_MIN_WORKING_SET: usize = 64 * 1024 * 1024;
/// Upper bound passed alongside the floor; soft (MAX_DISABLE), so it never
/// caps legitimate growth (screen capture buffers etc.).
pub const DAEMON_MAX_WORKING_SET: usize = 512 * 1024 * 1024;
// The floor must cover the cold takeover path (a trimmed 6.5 MB working set
// is what stalled) without hoarding host memory.
const _: () = assert!(
    DAEMON_MIN_WORKING_SET >= 32 * 1024 * 1024
        && DAEMON_MIN_WORKING_SET < DAEMON_MAX_WORKING_SET
        && DAEMON_MAX_WORKING_SET <= 1024 * 1024 * 1024
);

// Win32 memory-state/protection values (winnt.h), spelled out so the pure
// lock planner below compiles and is tested on every platform.
pub const WIN_MEM_COMMIT: u32 = 0x1000;
pub const WIN_PAGE_NOACCESS: u32 = 0x01;
pub const WIN_PAGE_GUARD: u32 = 0x100;
/// Working-set headroom kept free under the floor after locking the image
/// (VirtualLock's own overhead plus the daemon's hot heap and stacks).
pub const IMAGE_LOCK_HEADROOM: usize = 16 * 1024 * 1024;

/// One `VirtualQuery` region, platform-neutral for the lock planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemRegion {
    pub base: usize,
    pub size: usize,
    pub alloc_base: usize,
    pub state: u32,
    pub protect: u32,
}

/// Ranges of the daemon image (`alloc_base == image_base`) that can be
/// `VirtualLock`ed: committed, accessible, non-guard. Adjacent lockable
/// regions are merged so each becomes a single lock call.
pub fn image_lock_ranges(regions: &[MemRegion], image_base: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for r in regions {
        let lockable = r.alloc_base == image_base
            && r.size > 0
            && r.state == WIN_MEM_COMMIT
            && r.protect & 0xFF != WIN_PAGE_NOACCESS
            && r.protect & 0xFF != 0
            && r.protect & WIN_PAGE_GUARD == 0;
        if !lockable {
            continue;
        }
        match out.last_mut() {
            Some((b, s)) if *b + *s == r.base => *s += r.size,
            _ => out.push((r.base, r.size)),
        }
    }
    out
}

/// Whether locking `bytes` still leaves [`IMAGE_LOCK_HEADROOM`] under the
/// hard working-set floor (VirtualLock fails past the minimum).
pub fn image_lock_fits_floor(bytes: usize) -> bool {
    bytes.saturating_add(IMAGE_LOCK_HEADROOM) <= DAEMON_MIN_WORKING_SET
}

/// Production 2026-11-14: the hard floor alone did not keep the daemon
/// resident on an over-committed host — its working set sat at 7.8 MB with
/// the 64 MB hard-min flag still set, and the first enter after a quiet
/// spell hard-faulted the cold apply path back in from the exe on a spinning
/// HDD (7.5 s). Lock every committed page of the image instead; returns the
/// bytes actually locked (0 when the image does not fit under the floor).
#[cfg(windows)]
pub(super) fn lock_daemon_image() -> usize {
    use windows_sys::Win32::System::Memory::{VirtualLock, VirtualQuery, MEMORY_BASIC_INFORMATION};
    let query = |addr: usize| -> Option<MemRegion> {
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe {
            VirtualQuery(
                addr as *const std::ffi::c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        (n != 0).then_some(MemRegion {
            base: mbi.BaseAddress as usize,
            size: mbi.RegionSize,
            alloc_base: mbi.AllocationBase as usize,
            state: mbi.State,
            protect: mbi.Protect,
        })
    };
    let Some(anchor) = query(lock_daemon_image as *const () as usize) else {
        return 0;
    };
    let image_base = anchor.alloc_base;
    let mut regions = Vec::new();
    let mut addr = image_base;
    while let Some(r) = query(addr) {
        if r.alloc_base != image_base || r.size == 0 {
            break;
        }
        addr = r.base + r.size;
        regions.push(r);
    }
    let ranges = image_lock_ranges(&regions, image_base);
    let total: usize = ranges.iter().map(|(_, s)| s).sum();
    if image_lock_fits_floor(total) {
        return ranges
            .into_iter()
            .filter(|(b, s)| unsafe { VirtualLock(*b as *const std::ffi::c_void, *s) } != 0)
            .map(|(_, s)| s)
            .sum();
    }
    // Unoptimized debug test binaries include large DWARF/COFF sections that
    // push the full mapped image past the 48 MiB budget. Lock executable text
    // regions first, capped at the headroom-safe budget, so hot code pages
    // stay resident even on debug builds.
    let budget = DAEMON_MIN_WORKING_SET.saturating_sub(IMAGE_LOCK_HEADROOM);
    let exec_regions: Vec<MemRegion> = regions
        .iter()
        .copied()
        .filter(|r| (r.protect & 0xF0) != 0)
        .collect();
    let prioritized = if exec_regions.is_empty() {
        ranges
    } else {
        image_lock_ranges(&exec_regions, image_base)
    };
    let mut locked = 0usize;
    for (base, size) in prioritized {
        let remaining = budget.saturating_sub(locked);
        if remaining < 4096 {
            break;
        }
        let slice = size.min(remaining) & !0xFFF;
        if slice == 0 {
            continue;
        }
        if unsafe { VirtualLock(base as *const std::ffi::c_void, slice) } != 0 {
            locked += slice;
        }
    }
    locked
}

/// Whether a process running at `class` must be lifted to AboveNormal.
/// Returns true when the daemon's Windows priority class sits below `High`
/// (Idle, BelowNormal, Normal, AboveNormal).
/// Never demotes High/Realtime; unknown values are treated as needing it.
pub fn daemon_priority_needs_raise(class: u32) -> bool {
    !matches!(class, WIN_HIGH_PRIORITY_CLASS | WIN_REALTIME_PRIORITY_CLASS)
}

/// What [`raise_daemon_responsiveness`] managed to apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DaemonResponsiveness {
    /// Priority class was below AboveNormal before the call.
    pub priority_was_low: bool,
    /// Priority class is AboveNormal or higher after the call.
    pub priority_ok: bool,
    /// EcoQoS execution-speed throttling opted out.
    pub throttling_disabled: bool,
    /// Hard working-set floor installed.
    pub working_set_pinned: bool,
    /// Bytes of the daemon image locked resident (VirtualLock).
    pub image_locked_bytes: usize,
}

/// Production 2026-11-13: the Windows daemon inherited BelowNormal from the
/// scheduled-task launcher (Task Scheduler default priority 7) and shared it
/// with a 35-thread CPU miner, while the idle trimmer cut its working set to
/// 6.5 MB. The first edge push after a quiet spell then paged the cold
/// takeover path back in under contention — 2.9 s from the fast-push
/// decision to the takeover request; every later entry was instant. An
/// input-sharing daemon is latency-critical, so on start it lifts itself to
/// AboveNormal, opts out of EcoQoS throttling and pins a resident floor.
/// Each step is best-effort and independent; the report says what held.
#[cfg(windows)]
pub fn raise_daemon_responsiveness() -> DaemonResponsiveness {
    use windows_sys::Win32::System::Memory::{
        SetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MIN_ENABLE,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetPriorityClass, ProcessPowerThrottling, SetPriorityClass,
        SetProcessInformation, ABOVE_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE,
    };
    let mut report = DaemonResponsiveness::default();
    unsafe {
        let process = GetCurrentProcess();
        let before = GetPriorityClass(process);
        report.priority_was_low = daemon_priority_needs_raise(before);
        if report.priority_was_low && SetPriorityClass(process, HIGH_PRIORITY_CLASS) == 0 {
            SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS);
        }
        let after = GetPriorityClass(process);
        report.priority_ok =
            !daemon_priority_needs_raise(after) || after == WIN_ABOVE_NORMAL_PRIORITY_CLASS;

        // ControlMask selects the policy, StateMask=0 turns it OFF.
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        report.throttling_disabled = SetProcessInformation(
            process,
            ProcessPowerThrottling,
            &state as *const PROCESS_POWER_THROTTLING_STATE as *const std::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        ) != 0;

        report.working_set_pinned = SetProcessWorkingSetSizeEx(
            process,
            DAEMON_MIN_WORKING_SET,
            DAEMON_MAX_WORKING_SET,
            QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE,
        ) != 0;
    }
    // After the floor: VirtualLock is bounded by the working-set minimum.
    if report.working_set_pinned {
        report.image_locked_bytes = lock_daemon_image();
    }
    report
}

/// §218: macOS is not a starvation-free analogue — an input-sharing daemon
/// competes with miner/encoder-class CPU loads exactly like the Windows one
/// (production: high system CPU made the Mac controller's mouse on the
/// Windows peer visibly laggy; the screen pump runs zstd/OpenH264 encoding
/// inline on the shared tokio workers while the CGEvent tap and the capture
/// worker sat at default QoS under them). Lift the calling thread to
/// `userInitiated` QoS — the pthread analogue of the Windows AboveNormal
/// lift above — and report what the kernel granted. Best-effort: a denied
/// call is reported honestly, never fatal.
#[cfg(target_os = "macos")]
pub fn raise_daemon_responsiveness() -> DaemonResponsiveness {
    let mut report = DaemonResponsiveness::default();
    unsafe {
        let before = qos_sys::qos_class_self();
        const USER_INITIATED: i32 = qos_sys::QOS_CLASS_USER_INITIATED;
        report.priority_was_low = before < USER_INITIATED;
        // Never demote an already-elevated thread (Windows
        // daemon_priority_needs_raise alignment: High/Realtime stay).
        if report.priority_was_low {
            report.priority_ok = qos_sys::pthread_set_qos_class_self_np(USER_INITIATED, 0) == 0
                && qos_sys::qos_class_self() >= USER_INITIATED;
        } else {
            report.priority_ok = true;
        }
        // Honest report: this platform has no EcoQoS analogue and installs
        // no working-set floor — those fields stay false here (review §218).
    }
    report
}

/// §218: lift the CALLING thread to `userInteractive` QoS. The CGEvent tap
/// runloop must sit above the daemon's own encoder/pump load (its callback
/// latency is the first deadline in the input chain — WindowServer delivers
/// HID events to the tap synchronously, and a starved tap both delays
/// roams and lets macOS consider disabling it). Must be called ON the
/// spawned thread, before the runloop starts. Best-effort; returns whether
/// the thread is at the class after the call.
#[cfg(target_os = "macos")]
pub fn set_current_thread_user_interactive() -> bool {
    // SAFETY: documented pthread QoS setter + pure class read, both apply
    // to the caller only.
    unsafe {
        qos_sys::qos_class_self() >= qos_sys::QOS_CLASS_USER_INTERACTIVE
            || qos_sys::pthread_set_qos_class_self_np(qos_sys::QOS_CLASS_USER_INTERACTIVE, 0) == 0
    }
}

/// Raw `sys/qos.h` + `pthread/qos.h` surface for this module (libc does not
/// export the QoS API). Single declaration site — every QoS call here goes
/// through this block. Constants mirror `sys/qos.h`:
/// USER_INTERACTIVE=0x21 > USER_INITIATED=0x19 > DEFAULT=0x15 >
/// UTILITY=0x11 > BACKGROUND=0x09 > UNSPECIFIED=0x00.
#[cfg(target_os = "macos")]
pub(super) mod qos_sys {
    pub(crate) const QOS_CLASS_USER_INTERACTIVE: i32 = 0x21;
    pub(crate) const QOS_CLASS_USER_INITIATED: i32 = 0x19;
    unsafe extern "C" {
        pub(crate) fn pthread_set_qos_class_self_np(qos_class: i32, relative_priority: i32) -> i32;
        pub(crate) fn qos_class_self() -> i32;
    }
}

/// §231 Windows twin: lift the CALLING thread to THREAD_PRIORITY_HIGHEST.
/// Under heavy CPU load (production: miner pegging every core) the LL hook
/// thread and the capture worker starved behind normal-priority threads; a
/// late LL mouse hook makes the whole desktop pointer stutter, and Windows
/// silently drops hooks that exceed LowLevelHooksTimeout. Inside the
/// ABOVE_NORMAL process class, HIGHEST lands at base priority 12.
#[cfg(windows)]
pub fn set_current_thread_user_interactive() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    // SAFETY: pseudo-handle of the calling thread; documented setter.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) != 0 }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn set_current_thread_user_interactive() -> bool {
    false
}

/// Convert `ms` milliseconds to Mach absolute time units given `mach_timebase_info` `(numer, denom)`.
pub fn mach_ms_to_abs(ms: u64, numer: u32, denom: u32) -> Option<u32> {
    if ms == 0 || numer == 0 || denom == 0 {
        return None;
    }
    let ns = (ms as u128).checked_mul(1_000_000)?;
    let abs = ns.checked_mul(denom as u128)? / (numer as u128);
    u32::try_from(abs).ok().filter(|&v| v > 0)
}

/// Lift ONLY the lock-free OS input hook callback thread above heavy CPU loads.
///
/// On Windows, `THREAD_PRIORITY_HIGHEST` (base 12) can still be preempted under
/// full-core CPU saturation or foreground boosts; `THREAD_PRIORITY_TIME_CRITICAL`
/// (15) preempts normal and above-normal workloads without elevating the whole
/// process to `REALTIME_PRIORITY_CLASS`.
///
/// On macOS, `pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE)` is capped
/// at ~37T on LaunchAgent/Accessory processes while WindowServer/compositors run
/// much higher. Promoting the tap thread via Mach `THREAD_TIME_CONSTRAINT_POLICY`
/// lifts it to real-time (`97R`) so `CGEventTap` callbacks are never timed out
/// under CPU saturation. Safe ONLY on bounded, lock-free, allocation-free threads.
#[cfg(windows)]
pub fn promote_current_thread_realtime_input() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    };
    if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) } != 0 {
        return true;
    }
    set_current_thread_user_interactive()
}

#[cfg(target_os = "macos")]
pub fn promote_current_thread_realtime_input() -> bool {
    let qos_ok = set_current_thread_user_interactive();
    #[repr(C)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }
    #[repr(C)]
    struct ThreadTimeConstraintPolicy {
        period: u32,
        computation: u32,
        constraint: u32,
        preemptible: i32,
    }
    const THREAD_TIME_CONSTRAINT_POLICY: u32 = 2;
    const THREAD_TIME_CONSTRAINT_POLICY_COUNT: u32 = 4;
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
        fn mach_thread_self() -> u32;
        static mach_task_self_: u32;
        fn mach_port_deallocate(task: u32, name: u32) -> i32;
        fn thread_policy_set(
            thread: u32,
            flavor: u32,
            policy_info: *const ThreadTimeConstraintPolicy,
            count: u32,
        ) -> i32;
    }
    let mut tb = MachTimebaseInfo { numer: 0, denom: 0 };
    let mut mach_ok = false;
    unsafe {
        if mach_timebase_info(&mut tb) == 0 {
            if let (Some(computation), Some(constraint)) = (
                mach_ms_to_abs(1, tb.numer, tb.denom),
                mach_ms_to_abs(4, tb.numer, tb.denom),
            ) {
                let thread = mach_thread_self();
                let policy = ThreadTimeConstraintPolicy {
                    period: 0,
                    computation,
                    constraint,
                    preemptible: 1,
                };
                mach_ok = thread_policy_set(
                    thread,
                    THREAD_TIME_CONSTRAINT_POLICY,
                    &policy,
                    THREAD_TIME_CONSTRAINT_POLICY_COUNT,
                ) == 0;
                let _ = mach_port_deallocate(mach_task_self_, thread);
            }
        }
    }
    mach_ok || qos_ok
}

#[cfg(all(target_os = "macos", test))]
pub(super) fn is_current_thread_realtime_macos() -> bool {
    #[repr(C)]
    struct ThreadTimeConstraintPolicy {
        period: u32,
        computation: u32,
        constraint: u32,
        preemptible: i32,
    }
    const THREAD_TIME_CONSTRAINT_POLICY: u32 = 2;
    unsafe extern "C" {
        fn mach_thread_self() -> u32;
        static mach_task_self_: u32;
        fn mach_port_deallocate(task: u32, name: u32) -> i32;
        fn thread_policy_get(
            thread: u32,
            flavor: u32,
            policy_info: *mut ThreadTimeConstraintPolicy,
            count: *mut u32,
            get_default: *mut i32,
        ) -> i32;
    }
    let mut policy = ThreadTimeConstraintPolicy {
        period: 0,
        computation: 0,
        constraint: 0,
        preemptible: 0,
    };
    let mut count = 4u32;
    let mut get_default = 0i32;
    unsafe {
        let thread = mach_thread_self();
        let rc = thread_policy_get(
            thread,
            THREAD_TIME_CONSTRAINT_POLICY,
            &mut policy,
            &mut count,
            &mut get_default,
        );
        let _ = mach_port_deallocate(mach_task_self_, thread);
        rc == 0
            && get_default == 0
            && policy.computation > 0
            && policy.constraint >= policy.computation
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn promote_current_thread_realtime_input() -> bool {
    false
}

/// Opt the daemon out of macOS App Nap / timer coalescing for process lifetime.
#[cfg(target_os = "macos")]
pub fn disable_process_app_nap() -> bool {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{msg_send, sel};
    use objc2_foundation::NSString;
    use std::sync::OnceLock;

    // NSActivityUserInitiatedAllowingIdleSystemSleep (0x00EF_FFFF) | NSActivityLatencyCritical (0xFF00_0000_00)
    const APP_NAP_OPT_OUT: u64 = 0x0000_00FF_00EF_FFFF;
    static ACTIVITY_OK: OnceLock<bool> = OnceLock::new();
    *ACTIVITY_OK.get_or_init(|| unsafe {
        let Some(cls) = AnyClass::get(c"NSProcessInfo") else {
            return false;
        };
        let info: Option<Retained<AnyObject>> = msg_send![cls, processInfo];
        let Some(info) = info else {
            return false;
        };
        let has_sel: bool =
            msg_send![&*info, respondsToSelector: sel!(beginActivityWithOptions:reason:)];
        if !has_sel {
            return false;
        }
        let reason = NSString::from_str("Low-latency global mouse/keyboard sharing");
        let token: Option<Retained<AnyObject>> = msg_send![
            &*info,
            beginActivityWithOptions: APP_NAP_OPT_OUT,
            reason: &*reason
        ];
        match token {
            Some(tok) => {
                std::mem::forget(tok);
                true
            }
            None => false,
        }
    })
}

#[cfg(not(target_os = "macos"))]
pub fn disable_process_app_nap() -> bool {
    false
}

/// §218: tokio `on_thread_start` hook — per-WORKER-THREAD lift to
/// `userInitiated` QoS. Deliberately NOT `raise_daemon_responsiveness`:
/// on macOS that function is a per-thread QoS call, but on Windows it is a
/// PROCESS-level lift (priority class + working-set pin + image lock) that
/// `cmd_core::run` already applied exactly once at startup — rerunning it
/// from every worker thread would redo the whole working-set/image-lock
/// sweep N times for nothing. §231: on Windows each worker gets a
/// per-thread THREAD_PRIORITY_ABOVE_NORMAL (the input relay path runs on
/// these workers and starved under CPU load at normal priority).
pub fn lift_current_thread_user_initiated() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        };
        // SAFETY: pseudo-handle of the calling thread; documented setter.
        if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) } == 0 {
            tracing::debug!("tokio worker: thread priority lift declined");
        }
    }
    #[cfg(target_os = "macos")]
    {
        // The tokio workers have no other observability path: a declined
        // lift must show up in the log like the tap/capture threads' debug
        // lines do, or "worker lifted" vs "worker still default QoS" is
        // indistinguishable when debugging latency under load.
        let report = raise_daemon_responsiveness();
        if !report.priority_ok {
            tracing::debug!(
                ?report,
                "tokio worker: QoS lift declined; running at inherited class"
            );
        }
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn raise_daemon_responsiveness() -> DaemonResponsiveness {
    DaemonResponsiveness::default()
}

/// Configure a `45719` input TCP socket for minimal queueing latency:
/// enable `TCP_NODELAY`, cap kernel buffers via [`tetherly_net::configure_low_latency_tcp`],
/// and on macOS tag `SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VO` (4) so Wi-Fi
/// WMM prioritizes interactive pointer frames over bulk background transfers.
pub fn configure_low_latency_input_tcp(stream: &tokio::net::TcpStream) {
    tetherly_net::configure_low_latency_tcp(stream);
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
        const NET_SERVICE_TYPE_VO: libc::c_int = 4;
        let val: libc::c_int = NET_SERVICE_TYPE_VO;
        unsafe {
            let _ = libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                SO_NET_SERVICE_TYPE,
                &val as *const libc::c_int as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}
