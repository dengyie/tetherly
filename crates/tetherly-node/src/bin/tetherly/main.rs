// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Desktop CLI: LAN + optional EasyTier sidecar overlay.

// GUI subsystem on Windows: `tetherly run` is a tray-resident daemon, not a
// console tool. Without this the console host (conhost) opens a visible
// window whenever the binary is launched by the autostart scheduled task or
// Explorer — the TUI-equivalent of a stray black rectangle next to the tray
// icon. `tetherly-cli` and the other CLI bins stay console-subsystem: they
// are piping tools. Logs go to the rotating `tetherly.log` (logsink); stdout
// is mirrored only when it is a terminal.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tetherly_node::{Node, NodeConfig, SystemSink};
use tracing::{info, warn};

// ---- CLI surface & shared handlers (`cli_common`) ----
mod cli;
pub(crate) use cli::*;
pub(crate) use tetherly_node::cli_common::*;

// ---- bin-specific dispatch + run handler ----
mod cmd_core;
mod dispatch;
use dispatch::dispatch;

fn main() -> Result<()> {
    // GUI-subsystem binaries have no console at all; stdout/stderr writes
    // would fail outright on Windows (ERROR_INVALID_HANDLE) and every
    // eprintln! diagnostic — the whole [takeover] chain — would panic
    // silently via the panic-in-println path. Detach the parent-inherited
    // console (present when launched from a terminal or when the scheduled
    // task grants one) so writes become harmless no-ops, mirroring the unix
    // SIGPIPE defaulting below. Declared locally instead of via the
    // windows-sys feature tree: kernel32 has exported FreeConsole since
    // forever, and one extern beats a whole extra crate feature gate.
    #[cfg(all(windows, not(debug_assertions)))]
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn FreeConsole() -> i32;
        }
        FreeConsole();
    }
    // A closed downstream pipe (`tetherly accept | head`) must end the
    // process quietly like any classic tool, not panic in println!.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    // Windows debug builds only get a 1 MiB primary thread stack, which can
    // overflow inside unoptimized CLI/tokio setup before dispatch runs. Keep
    // `main()` tiny and run the full entry point on an 8 MiB stack thread.
    // Non-Windows platforms (macOS primary threads already have 8 MiB stack,
    // and NSApplication::run + DispatchQueue::main REQUIRE the true OS main
    // thread) invoke `run_main()` directly.
    #[cfg(windows)]
    {
        let handle = std::thread::Builder::new()
            .name("tetherly-entry".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(run_main)?;
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("tetherly-entry thread panicked"))?
    }
    #[cfg(not(windows))]
    {
        run_main()
    }
}

fn run_main() -> Result<()> {
    tetherly_node::platform::init_process_dpi_awareness();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--internal-restore-user-cursors") {
        std::process::exit(tetherly_node::platform::run_restore_user_cursors_helper());
    }
    let effective_args = if args.len() <= 1 || (args.len() == 2 && args[1].starts_with("-psn_")) {
        vec![args[0].clone(), "run".into()]
    } else {
        args
    };

    let cli = Cli::parse_from(&effective_args);

    // Self-contained Windows SYSTEM Session-0 -> interactive console session relaunch:
    // when Task Scheduler runs `tetherly.exe run` as LocalSystem in Session 0, spawn
    // the real daemon onto the active user's `winsta0\default` desktop with
    // `--data-dir <user LOCALAPPDATA>\tetherly` and exit this trampoline cleanly.
    if matches!(&cli.cmd, Cmd::Run { .. }) {
        if let Some(code) = tetherly_node::platform::maybe_relaunch_system_into_console_session(
            &effective_args,
            cli.data_dir.as_deref(),
        ) {
            std::process::exit(code);
        }
    }

    // The log lives in the effective data dir: the Windows SYSTEM launcher
    // passes --data-dir, and default_data_dir() under LocalSystem resolves
    // to the hidden systemprofile tree (an unbounded 3.7 MB duplicate there,
    // 2026-11-14).
    let data_dir = cli
        .data_dir
        .clone()
        .unwrap_or_else(tetherly_node::store::default_data_dir);
    let _ = tetherly_node::store::ensure_dir(&data_dir);
    let stdout_tty = std::io::stdout().is_terminal();
    // One tracing pipeline: rotating tetherly.log, live-reloadable filter
    // (`POST /api/log/level`), panic hook. See `tetherly_node::logging`.
    tetherly_node::logging::init(&data_dir, stdout_tty);
    if matches!(&cli.cmd, Cmd::Run { .. }) {
        tetherly_node::logging::install_crash_dump_handler(&data_dir);
    }
    // P0-1: client commands authenticate privileged loopback routes with the
    // running daemon's per-start token. `run` mints its own in spawn_ui.
    if !matches!(&cli.cmd, Cmd::Run { .. }) {
        let token = std::env::var("TETHERLY_API_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .or_else(|| tetherly_node::apitoken::read(&data_dir))
            .or_else(|| tetherly_node::apitoken::read_client(&data_dir));
        tetherly_node::set_api_token(token);
    }
    if matches!(&cli.cmd, Cmd::Run { .. }) {
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            pid = std::process::id(),
            os = std::env::consts::OS,
            arch = std::env::consts::ARCH,
            data_dir = %data_dir.display(),
            filter = %tetherly_node::logging::control()
                .map(|c| c.current())
                .unwrap_or_default(),
            "tetherly daemon starting"
        );
    }
    // v0.2.99: one daemon per data dir, taken before any token is minted or
    // socket bound (a losing duplicate used to rotate the live tokens and
    // then die on AddrInUse). Held until the process exits. The wait covers
    // a self-restart, whose predecessor exits within ~1 s.
    let _instance_lock = if matches!(&cli.cmd, Cmd::Run { .. }) {
        match tetherly_node::instance_lock::acquire(&data_dir, std::time::Duration::from_secs(5)) {
            Ok(lock) => Some(lock),
            Err(e @ tetherly_node::instance_lock::LockError::Held(_)) => {
                // Exit 0: a clean exit keeps launchd (KeepAlive
                // SuccessfulExit=false) and the logon task from respawning.
                tracing::warn!(error = %e, "daemon already running; this instance exits");
                eprintln!("tetherly: {e}; exiting");
                return Ok(());
            }
            Err(e) => {
                tracing::warn!(error = %e, "instance lock unavailable; starting without it");
                None
            }
        }
    } else {
        None
    };
    if std::env::var("TETHERLY_INSECURE_LOG").ok().as_deref() == Some("1") {
        tracing::warn!("TETHERLY_INSECURE_LOG=1 is set; debug profile only");
    }

    #[cfg(target_os = "macos")]
    if matches!(&cli.cmd, Cmd::Run { .. }) {
        let ui_port = match &cli.cmd {
            Cmd::Run { ui_port, .. } => ui_port.unwrap_or(45716),
            _ => 45716,
        };
        let device_name = cli
            .name
            .clone()
            .or_else(|| tetherly_node::store::load_node_name(&data_dir))
            .unwrap_or_else(|| "Tetherly".into());
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<i32>();

        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 4))
            .unwrap_or(4);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .max_blocking_threads(16)
            .enable_all()
            // §218: every runtime worker gets the userInitiated lift — the
            // screen pump runs its zstd/OpenH264 encode inline on these
            // threads and, at default QoS, starves the input capture chain
            // under high CPU (macOS mouse-on-Windows lag). The tap thread
            // gets the higher userInteractive class separately in
            // start_input_hooks. macOS-only: raise_daemon_responsiveness is
            // a per-thread QoS call here, while on Windows it is a
            // PROCESS-level lift (SetPriorityClass + working-set pin +
            // image lock) that cmd_core::run already applied exactly once —
            // rerunning it per worker thread would redo the whole
            // working-set/image-lock sweep N times for nothing.
            .on_thread_start(tetherly_node::platform::lift_current_thread_user_initiated)
            .build()?;

        std::thread::spawn(move || {
            let code = match rt.block_on(async move { dispatch(cli).await }) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("tetherly runtime error: {e}");
                    1
                }
            };
            let _ = shutdown_tx.send(code);
        });

        tetherly_node::platform::tray::run_macos_tray_on_main_thread(
            ui_port,
            device_name,
            shutdown_rx,
        );
        return Ok(());
    }

    // §227: the Windows tray panel child owns the main thread as a COM STA
    // with a plain Win32 message pump — no tokio runtime, exit code from the
    // pump (0 closed, 2 WebView2 unavailable → dashboard opened instead).
    #[cfg(windows)]
    if let Cmd::TrayPanel {
        ui_port,
        anchor_hwnd,
        anchor_x,
        anchor_y,
    } = &cli.cmd
    {
        let code = tetherly_node::platform::tray::run_tray_panel_process(
            *ui_port,
            *anchor_hwnd,
            *anchor_x,
            *anchor_y,
        );
        std::process::exit(code);
    }

    // v0.2.89: the drag probe child also needs an STA main thread (OLE).
    #[cfg(windows)]
    if let Cmd::DragProbe { ui_port, probe_id } = &cli.cmd {
        let code = tetherly_node::platform::drag_probe::run_drag_probe_process(*ui_port, *probe_id);
        std::process::exit(code);
    }
    #[cfg(windows)]
    if let Cmd::DragSource {
        ui_port,
        drag_id,
        session,
    } = &cli.cmd
    {
        let code = tetherly_node::platform::drag_source::run_drag_source_process(
            *ui_port, *drag_id, *session,
        );
        std::process::exit(code);
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(4);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(16)
        .enable_all()
        // §218: same per-worker lift as the tray daemon arm (see above).
        .on_thread_start(tetherly_node::platform::lift_current_thread_user_initiated)
        .build()?;
    rt.block_on(Box::pin(dispatch(cli)))
}
