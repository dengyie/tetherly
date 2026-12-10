// SPDX-License-Identifier: Apache-2.0 OR MIT
//! `run`/`identity` + re-exports of shared loopback command handlers.

use super::*;
pub(crate) use tetherly_node::cli_common::cmd_core_shared::*;

/// `tetherly identity` -- Identity arm of the top-level dispatch.
pub(crate) async fn identity(cfg: NodeConfig) -> Result<()> {
    let node = Node::start(cfg)?;
    println!("{}", node.identity().device_id());
    Ok(())
}

/// `tetherly run` -- Run arm of the top-level dispatch.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    mut cfg: NodeConfig,
    port: u16,
    overlay_cidr: Option<String>,
    no_overlay: bool,
    relay_addr: Option<String>,
    relay_token: Option<String>,
    screen_adb: Option<String>,
    screen_codec: String,
    screen_bitrate: String,
    screen_fps: String,
    screen_scale: String,
    screen_profile: String,
    screen_qp: Option<String>,
    screen_matrix: String,
    screen_playout: String,
    screen_cursor: String,
    screen_squelch: String,
    screen_fec: String,
    screen_pacer: String,
    screen_trendline: String,
    screen_harq: String,
    screen_twcc: String,
    screen_probe: String,
    screen_sync: String,
    screen_latency: String,
    screen_display: u8,
    file_port: Option<u16>,
    input_port: Option<u16>,
    screen_port: Option<u16>,
    ui_port: Option<u16>,
    ancs: Option<String>,
) -> Result<()> {
    cfg.control_port = port;
    // Real presentation: received frames open a window via GDI BitBlt.
    cfg.screen_sink = Some(Arc::new(SystemSink::new()));
    // Real injection for the controlled side (45719): received key and
    // mouse events drive SendInput. Harmless while no visitor holds
    // the seat (nothing arrives until the controller crosses an edge).
    cfg.input_sink = Some(Arc::new(std::sync::Mutex::new(
        tetherly_node::SystemInputSink,
    )));
    cfg.screen_bitrate_auto = screen_bitrate.eq_ignore_ascii_case("auto");
    if !cfg.screen_bitrate_auto {
        cfg.screen_bitrate_kbps = screen_bitrate
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("--screen-bitrate must be `auto` or a kbit/s number"))?;
    }
    cfg.screen_fps_auto = screen_fps.eq_ignore_ascii_case("auto");
    if !cfg.screen_fps_auto {
        cfg.screen_fps = screen_fps.trim().parse().map_err(|_| {
            anyhow::anyhow!("--screen-fps must be `auto` or an integer FPS (5..=120)")
        })?;
    }
    cfg.screen_scale_auto = screen_scale.eq_ignore_ascii_case("auto");
    if !cfg.screen_scale_auto {
        cfg.screen_scale_pct = screen_scale.trim().parse().map_err(|_| {
            anyhow::anyhow!("--screen-scale must be `auto` or an integer percentage (25..=100)")
        })?;
    }
    cfg.screen_profile_auto = screen_profile.eq_ignore_ascii_case("auto");
    if !cfg.screen_profile_auto {
        cfg.screen_profile = screen_profile
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("--screen-profile must be `auto`, `text`, or `motion`"))?;
    }
    if let Some(qp_str) = screen_qp {
        let parts: Vec<&str> = qp_str.split("..").collect();
        if parts.len() == 2 {
            let min_qp = parts[0]
                .trim()
                .parse::<u8>()
                .map_err(|_| anyhow::anyhow!("--screen-qp invalid min QP (0..=51)"))?;
            let max_qp = parts[1]
                .trim()
                .parse::<u8>()
                .map_err(|_| anyhow::anyhow!("--screen-qp invalid max QP (0..=51)"))?;
            cfg.screen_qp_min = min_qp.clamp(0, 51);
            cfg.screen_qp_max = max_qp.clamp(0, 51);
        } else if let Ok(single) = qp_str.trim().parse::<u8>() {
            cfg.screen_qp_min = single.clamp(0, 51);
            cfg.screen_qp_max = single.clamp(0, 51);
        } else {
            anyhow::bail!(
                "--screen-qp must be `min..max` (e.g. `12..35`) or a single integer (0..=51)"
            );
        }
    }
    cfg.screen_matrix_mode = match screen_matrix.trim().to_lowercase().as_str() {
        "auto" => tetherly_core::ScreenMatrixMode::Auto,
        "conservative" => tetherly_core::ScreenMatrixMode::Conservative,
        "manual" => tetherly_core::ScreenMatrixMode::Manual,
        _ => anyhow::bail!("--screen-matrix must be `auto`, `conservative`, or `manual`"),
    };
    cfg.screen_playout_mode = match screen_playout.trim().to_lowercase().as_str() {
        "adaptive" | "auto" => tetherly_core::ScreenPlayoutMode::Adaptive,
        "zerolatency" | "zero_latency" | "low_latency" | "interactive" => {
            tetherly_core::ScreenPlayoutMode::ZeroLatency
        }
        "smooth" | "video" => tetherly_core::ScreenPlayoutMode::Smooth,
        _ => {
            anyhow::bail!("--screen-playout must be `adaptive`, `zerolatency`, or `smooth`")
        }
    };
    cfg.screen_cursor_mode = match screen_cursor.trim().to_lowercase().as_str() {
        "decoupled" | "decouple" | "hw" | "hardware" => tetherly_core::ScreenCursorMode::Decoupled,
        "embedded" | "video" | "embed" => tetherly_core::ScreenCursorMode::Embedded,
        "hidden" | "hide" | "none" => tetherly_core::ScreenCursorMode::Hidden,
        _ => {
            anyhow::bail!("--screen-cursor must be `decoupled`, `embedded`, or `hidden`")
        }
    };
    cfg.screen_squelch_mode = match screen_squelch.trim().to_lowercase().as_str() {
        "auto" => tetherly_core::ScreenSquelchMode::Auto,
        "aggressive" => tetherly_core::ScreenSquelchMode::Aggressive,
        "disabled" | "off" | "none" => tetherly_core::ScreenSquelchMode::Disabled,
        _ => {
            anyhow::bail!("--screen-squelch must be `auto`, `aggressive`, or `disabled`")
        }
    };
    cfg.screen_fec_mode = match screen_fec.trim().parse::<tetherly_core::ScreenFecMode>() {
        Ok(mode) => mode,
        Err(_) => {
            anyhow::bail!(
                "--screen-fec must be `auto`, `conservative`, `aggressive`, or `disabled`"
            )
        }
    };
    cfg.screen_pacer_mode = match screen_pacer
        .trim()
        .parse::<tetherly_core::ScreenPacerMode>()
    {
        Ok(mode) => mode,
        Err(_) => {
            anyhow::bail!("--screen-pacer must be `auto`, `aggressive`, or `disabled`")
        }
    };
    cfg.screen_trendline_mode = match screen_trendline
        .trim()
        .parse::<tetherly_core::ScreenTrendlineMode>()
    {
        Ok(mode) => mode,
        Err(_) => {
            anyhow::bail!(
                "--screen-trendline must be `auto`, `aggressive`, `conservative`, or `disabled`"
            )
        }
    };
    cfg.screen_harq_mode = match screen_harq.trim().parse::<tetherly_core::ScreenHarqMode>() {
        Ok(mode) => mode,
        Err(_) => {
            anyhow::bail!(
                "--screen-harq must be `auto`, `aggressive`, `conservative`, or `disabled`"
            )
        }
    };
    cfg.screen_twcc_mode = match screen_twcc.trim().parse::<tetherly_core::ScreenTwccMode>() {
        Ok(mode) => mode,
        Err(_) => {
            anyhow::bail!(
                "--screen-twcc must be `auto`, `aggressive`, `conservative`, or `disabled`"
            )
        }
    };
    cfg.screen_probe_mode = match screen_probe
        .trim()
        .parse::<tetherly_core::ScreenProbeMode>()
    {
        Ok(mode) => mode,
        Err(_) => {
            anyhow::bail!(
                "--screen-probe must be `auto`, `aggressive`, `conservative`, or `disabled`"
            )
        }
    };
    cfg.screen_sync_mode = match screen_sync
        .trim()
        .parse::<tetherly_core::ScreenAudioSyncMode>()
    {
        Ok(mode) => mode,
        Err(_) => {
            anyhow::bail!("--screen-sync must be `auto`, `strict`, `loose`, or `disabled`")
        }
    };
    cfg.screen_latency_mode = match screen_latency
        .trim()
        .parse::<tetherly_core::ScreenProfilerMode>()
    {
        Ok(mode) => mode,
        Err(_) => {
            anyhow::bail!("--screen-latency must be `auto`, `detailed`, or `disabled`")
        }
    };
    cfg.screen_display_id = screen_display;
    let h264 = screen_codec.eq_ignore_ascii_case("h264");
    cfg.screen_codec_h264 = h264;
    let encode_codec: Arc<dyn tetherly_core::ScreenCodec> = if h264 {
        let sel = std::sync::Arc::new(tetherly_node::NegotiatedCodec::new(
            true,
            cfg.screen_bitrate_kbps.saturating_mul(1000),
            false,
        ));
        sel.set_fps(cfg.screen_fps);
        sel.set_scale_pct(cfg.screen_scale_pct);
        sel.set_content_profile(cfg.screen_profile);
        if cfg.screen_qp_min != tetherly_core::SCREEN_QP_MIN_DEFAULT
            || cfg.screen_qp_max != tetherly_core::SCREEN_QP_MAX_DEFAULT
        {
            sel.set_qp_range(cfg.screen_qp_min, cfg.screen_qp_max);
        }
        // The daemon's caps-merge hook flips this on when the peer
        // advertises screencodecs=h264; the CLI only sets the intent.
        sel.clone()
    } else {
        Arc::new(tetherly_node::ZstdCodec::default())
    };
    if let Some(serial) = screen_adb {
        // The screen is the adb device; encode it like DXGI.
        cfg.screen_source = Some(Arc::new(tetherly_node::EncodedSource::new(
            tetherly_node::AdbSource::new(Some(serial)),
            encode_codec,
        )));
    }
    if let Some(v) = file_port {
        cfg.file_port = v;
    }
    if let Some(v) = input_port {
        cfg.input_port = v;
    }
    if let Some(v) = screen_port {
        cfg.screen_port = v;
    }
    if let Some(v) = ui_port {
        cfg.ui_port = v;
    }
    if no_overlay {
        cfg.overlay.enabled = false;
    }
    if let Some(c) = overlay_cidr {
        cfg.overlay.cidrs = tetherly_node::parse_overlay_cidrs(&c);
    }
    if let Some(addr) = relay_addr {
        let trimmed = addr.trim();
        if !trimmed.is_empty() {
            cfg.relay.enabled = true;
            cfg.relay.addr = Some(trimmed.to_string());
        }
    }
    if let Some(tok) = relay_token {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            cfg.relay.token = Some(trimmed.to_string());
        }
    }
    // ANCS is optional and, on targets without a stack yet, honestly
    // absent; the pump below is only started when a link comes up.
    let ancs_link = match ancs.as_deref() {
        Some(address) => match tetherly_node::ancs::open(address) {
            Ok(Some(link)) => Some((address.to_string(), link)),
            Ok(None) => {
                info!("ANCS is not implemented on this platform; iPhone notifications stay off");
                None
            }
            Err(e) => {
                warn!(%e, "ANCS address {address} is malformed; iPhone notifications stay off");
                None
            }
        },
        None => None,
    };
    let (ancs_addr, inbound) = match ancs_link {
        Some((addr, (transport, inbound))) => {
            cfg.ancs = Some(transport);
            cfg.ancs_peripheral = addr.clone();
            (Some(addr), Some(inbound))
        }
        None => (None, None),
    };
    let ui_port = cfg.ui_port;
    let tray_data_dir = cfg.data_dir.clone();
    tetherly_node::platform::heal_user_cursor_scheme_once(&tray_data_dir);
    // Input sharing is latency-critical: lift the daemon out of the
    // launcher-inherited BelowNormal class and pin a resident floor before
    // any hook starts (see platform::raise_daemon_responsiveness).
    let responsiveness = tetherly_node::platform::raise_daemon_responsiveness();
    let app_nap_disabled = tetherly_node::platform::disable_process_app_nap();
    info!(
        priority_was_low = responsiveness.priority_was_low,
        priority_ok = responsiveness.priority_ok,
        throttling_disabled = responsiveness.throttling_disabled,
        working_set_pinned = responsiveness.working_set_pinned,
        image_locked_bytes = responsiveness.image_locked_bytes,
        app_nap_disabled,
        "daemon responsiveness"
    );
    let node = Node::start(cfg)?;
    struct WatchdogStopGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for WatchdogStopGuard {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let watchdog_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _watchdog_guard = WatchdogStopGuard(std::sync::Arc::clone(&watchdog_stop));
    {
        let rt = tokio::runtime::Handle::current();
        let stop = std::sync::Arc::clone(&watchdog_stop);
        let _ = std::thread::Builder::new()
            .name("tetherly-rt-watchdog".into())
            .spawn(move || {
                use std::sync::atomic::Ordering;
                use std::sync::mpsc::RecvTimeoutError;
                use std::time::{Duration, Instant};

                while !stop.load(Ordering::Relaxed) {
                    for _ in 0..5 {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
                    let sent_at = Instant::now();
                    rt.spawn(async move {
                        let _ = tx.send(());
                    });
                    match rx.recv_timeout(Duration::from_secs(2)) {
                        Ok(()) => {}
                        Err(RecvTimeoutError::Timeout) => {
                            tracing::warn!(
                                stall_ms = sent_at.elapsed().as_millis() as u64,
                                "tokio runtime stall detected: worker threads unresponsive"
                            );
                            let mut last_warn = Instant::now();
                            while !stop.load(Ordering::Relaxed) {
                                match rx.recv_timeout(Duration::from_secs(2)) {
                                    Ok(()) => {
                                        tracing::warn!(
                                            total_stall_ms = sent_at.elapsed().as_millis() as u64,
                                            "tokio runtime stall recovered"
                                        );
                                        break;
                                    }
                                    Err(RecvTimeoutError::Timeout) => {
                                        if last_warn.elapsed() >= Duration::from_secs(10) {
                                            tracing::warn!(
                                                stall_ms = sent_at.elapsed().as_millis() as u64,
                                                "tokio runtime still stalled"
                                            );
                                            last_warn = Instant::now();
                                        }
                                    }
                                    Err(RecvTimeoutError::Disconnected) => return,
                                }
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            });
    }
    let device_name = node.name();
    info!(device_id = %node.identity().device_id(), "run");
    // The REAL bound port (the old hardcode lied whenever --ui-port moved
    // the listener; spawn_ui binds after `Node::start` resolves cfg).
    info!(ui = node.ui_port(), "ui http://127.0.0.1");
    if let Some(inbound) = inbound {
        node.spawn_ancs_pump(inbound);
        info!(
            peripheral = ?ancs_addr,
            "ANCS link up; pair the iPhone in system Bluetooth settings if you have not"
        );
    }
    // Controller-side capture: low-level mouse hook for edge crossings;
    // the keyboard hook is armed only while the seat is remote.
    if let Err(e) = node.spawn_input_capture() {
        info!(%e, "input capture unavailable (key/mouse sharing stays off)");
    }
    // Background watcher: hot-arms input capture and auto-reconnects input data channel
    // for seamless, zero-disruption Deskflow-style cross-screen roaming.
    let link_watcher = node.clone_handle();
    let lock_watcher = node.clone_handle();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(500));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut stop = lock_watcher.shutdown_signal();
        loop {
            tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    lock_watcher.check_lock_expiry_and_fullscreen();
                }
            }
        }
    });
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            // Keep cached_screen_size() warm off-hook so real-time hooks never query OS display metrics.
            let _ = tetherly_node::platform::screen_size();
            // 1. Ensure input capture hooks are armed if accessibility permission is granted
            let has_topology_neighbors = !link_watcher.topology_layout().neighbors.is_empty();
            if !link_watcher.is_input_capture_active()
                && tetherly_node::platform::is_accessibility_trusted()
            {
                let status = link_watcher.input_tunnel_status();
                let policy = link_watcher.input_policy();
                if status.active
                    || policy.edge.is_some()
                    || has_topology_neighbors
                    || link_watcher.has_configured_hotkeys()
                {
                    let _ = link_watcher.ensure_input_capture();
                }
            }

            // 2. Auto-reconnect input data channel if edge or tunnel is active and channel is closed.
            //    Direction fight guard: while this node is the TARGET of an
            //    active inbound tunnel (the peer is our controller), never
            //    re-attach as controller — the two watchers would otherwise
            //    capture the direction back and forth every second, leaving
            //    both cursors driven and reverse control unusable.
            //    ADR-138: a non-embedded full-grab remote desktop session (or host
            //    SessionTarget) suppresses the watcher until it closes; embedded
            //    WebView sessions run independently and never pause roaming.
            let policy = link_watcher.input_policy();
            let status = link_watcher.input_tunnel_status();
            if link_watcher.remote_session_active() {
                link_watcher.remote_session_idle_check();
            }
            if link_watcher.remote_session_locks_local_roaming() {
                continue;
            }
            let being_controlled = link_watcher
                .active_tunnel_role()
                .is_some_and(|r| r.is_receiving());

            // 2b. Stranded remote seat reconciliation: the drive path can
            // cross into Remote with no viable outbound channel (reverse-roam
            // push over a channel the peer holds); when the user's hand then
            // stops, no local event ever runs the drive-path guard and the
            // seat sits Remote with MOUSE_RELAY swallowing the physical mouse
            // (production 2026-11-11). Rescue it on the tick — no user input
            // required.
            if link_watcher.reconcile_stranded_remote_seat() {
                continue;
            }

            // Recycle stale optimistic attach sessions: `input_tunnel_attach`
            // records role=Controller when SENDING the request; if the peer
            // vanished before answering, the session lingers as a Controller
            // tunnel the UI can see but that can never roam. Once the peer is
            // no longer live and the session is older than 5s, retries are
            // pointless — release so a fresh attach (watcher/edge-push) can
            // start cleanly. A live peer keeps its retry loop untouched.
            if status.active && !being_controlled && !link_watcher.input_channel_open().await {
                if let Some(s) = status.session.as_ref() {
                    // status.timestamp_ms is the daemon's own clock — the
                    // same clock that stamped started_at_ms.
                    let stale = s.role == tetherly_core::InputTunnelRole::Controller
                        && status.timestamp_ms.saturating_sub(s.started_at_ms) > 5000
                        && !link_watcher
                            .live_peers()
                            .iter()
                            .any(|p| p.device_id.to_string() == s.peer_id);
                    if stale {
                        tracing::warn!(peer = %s.peer_id, "releasing stale input tunnel session (peer gone, never accepted)");
                        let _ = link_watcher
                            .input_tunnel_release(Some("peer lost before accept"))
                            .await;
                    }
                }
            }

            // Pending-session debounce (production 2026-11-12): a live
            // Controller session with no channel yet is an attach whose
            // request/resp is still in flight — do not re-arm a fresh attach
            // every second while younger than 10s, while still allowing
            // `open_input` to dial the 45719 data channel immediately without a
            // 10s blind spot or double-dialing before `input_tunnel_attach`.
            let pending_controller_recent = status.session.as_ref().is_some_and(|s| {
                s.role == tetherly_core::InputTunnelRole::Controller
                    && status.timestamp_ms.saturating_sub(s.started_at_ms) < 10_000
            });

            if policy.enabled
                && (status.active || policy.edge.is_some() || has_topology_neighbors)
                && !being_controlled
                && !link_watcher.input_channel_open().await
            {
                if let Some((peer_id, resolved_edge)) = link_watcher.configured_roaming_target() {
                    let peers = link_watcher.live_peers();
                    if peers.iter().any(|p| p.device_id == peer_id) {
                        if !status.active && !pending_controller_recent {
                            if link_watcher.watcher_attach_claim(&peer_id) {
                                let result = link_watcher
                                    .input_tunnel_attach(
                                        &peer_id.to_string(),
                                        resolved_edge,
                                        None,
                                        None,
                                    )
                                    .await;
                                link_watcher.watcher_attach_clear();
                                if let Err(e) = result {
                                    tracing::warn!(%peer_id, %e, "input tunnel auto-attach failed; will retry next tick");
                                }
                            }
                        } else if let Err(e) = link_watcher.open_input(&peer_id).await {
                            tracing::debug!(%peer_id, %e, "input channel auto-reconnect retry");
                        } else if link_watcher.input_channel_open_sync() {
                            tracing::info!(%peer_id, "input channel auto-reconnected successfully");
                        } else {
                            tracing::debug!(%peer_id, "input channel auto-reconnect skipped (dial already in flight)");
                        }
                    }
                }
            }
        }
    });
    // Frame pump: grab + encode + send while a visitor is streaming.
    // Idle ticks are cheap (Ok(false)). Source errors are recoverable
    // (adb respawns on the next grab, DXGI retries): log and back off
    // instead of killing the pump, or the stream would be dead for
    // every future visitor until process restart.
    let pump = node.clone_handle();
    tokio::spawn(async move {
        let wake = pump.screen_pump_notify();
        let mut stop = pump.shutdown_signal();
        let mut backoff = std::time::Duration::from_millis(250);
        loop {
            if !pump.screen_is_streaming() {
                let notified = wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !pump.screen_is_streaming() {
                    tokio::select! {
                        _ = stop.changed() => {
                            if *stop.borrow() {
                                break;
                            }
                            continue;
                        }
                        _ = &mut notified => {}
                    }
                }
            }
            let sleep_dur = pump.screen_pacing_sleep_duration();
            tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(sleep_dur) => {}
            }
            if *stop.borrow() {
                break;
            }
            if !pump.screen_is_pacing_ready() {
                continue;
            }
            match pump.screen_send_frame().await {
                Ok(_) => backoff = std::time::Duration::from_millis(250),
                Err(e) => {
                    tracing::warn!(%e, "screen pump tick failed; backing off");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(std::time::Duration::from_secs(5));
                }
            }
        }
    });
    // Spawn cross-platform desktop system tray presence (Mac status bar / Windows notification area)
    let _tray = tetherly_node::platform::tray::spawn_tray(ui_port, device_name, tray_data_dir);

    // §6.3 tray takeover watchdog: while a shell claims `tray_owner=client`
    // the built-in tray hides; if the shell goes silent past the reclaim
    // window (keepalive fed by the SSE layer per frame + ping), the tray
    // comes back automatically. Check every 3s (reclaim timeout is 10s).
    {
        let node = node.clone_handle();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                if node.tray_keepalive_expired()
                    && matches!(
                        node.set_tray_owner(tetherly_api::TrayOwner::Daemon),
                        Ok((_, true))
                    )
                {
                    tracing::warn!("tray reclaim: shell keepalive expired; built-in tray restored");
                    tetherly_node::platform::tray::tray_set_visible(true);
                }
            }
        });
    }

    node.run().await?;
    let exit_code = node.requested_exit_code();
    if exit_code != 0 {
        drop(_tray);
        drop(node);
        std::process::exit(exit_code);
    }
    Ok(())
}

#[cfg(test)]
mod pin_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-pin-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §142: the CLI pin command speaks v1 pairing/pin — generate arms a PIN
    /// via `POST /api/v1/pairing/pin/rotate`, status reads it via
    /// `GET /api/v1/pairing/pin` (404 = none), clear revokes it via
    /// `DELETE /api/v1/pairing/pin` (204).
    #[tokio::test]
    async fn pin_command_round_trips_v1_pairing_pin() {
        let (node, dir) = temp_node("roundtrip");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        // Per-port token: the global set_api_token is process-wide and these
        // tests run concurrently — a sibling test's None would 401 this one.
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        // No PIN yet: `--status` must treat v1's 404 as "not armed".
        pin(true, false, false, port).await.unwrap();

        // Generate: v1 rotate returns 201 with a PinGrant.
        pin(false, false, false, port).await.unwrap();
        // Status now sees the active grant.
        pin(true, false, false, port).await.unwrap();

        // Clear: v1 DELETE returns 204, status returns to 404.
        pin(false, true, false, port).await.unwrap();
        pin(true, false, false, port).await.unwrap();

        // §9: the pin command must be off the frozen legacy routes entirely —
        // the daemon's legacy_routes observation (§129) stays empty.
        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/pin")),
            "pin command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }
}

#[cfg(test)]
mod health_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-health-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §143: the CLI health command speaks v1 — `GET /api/v1/health` +
    /// `GET /api/v1/system`, off the frozen legacy `/api/health` alias.
    #[tokio::test]
    async fn health_command_round_trips_v1() {
        let (node, dir) = temp_node("roundtrip");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        // Per-port token: the global set_api_token is process-wide and these
        // tests run concurrently — a sibling test's None would 401 this one.
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        health(false, port).await.unwrap();
        health(true, port).await.unwrap();

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/health")),
            "health command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }
}

#[cfg(test)]
mod peers_list_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-peers-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §144: the CLI peers inventory speaks v1 — `GET /api/v1/devices`,
    /// off the frozen legacy `/api/peers` alias.
    #[tokio::test]
    async fn peers_command_round_trips_v1_devices() {
        let (node, dir) = temp_node("roundtrip");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        // Empty roster: both plain and --json forms must render.
        super::cmd_peers::peers(false, false, None, 0, false, port)
            .await
            .unwrap();
        super::cmd_peers::peers(false, false, None, 0, true, port)
            .await
            .unwrap();

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/peers")),
            "peers command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }
}

#[cfg(test)]
mod status_sys_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-status-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §146: the CLI status view composes four v1 resources, off the frozen
    /// legacy `/api/state` alias.
    #[tokio::test]
    async fn status_command_round_trips_v1() {
        let (node, dir) = temp_node("status");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        status(false, 1, false, port).await.unwrap();
        status(false, 1, true, port).await.unwrap();

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/state")),
            "status command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }

    /// §146: the CLI sys view reads v1 diagnostics/sys, off the frozen
    /// legacy `/api/sys` alias.
    #[tokio::test]
    async fn sys_command_round_trips_v1() {
        let (node, dir) = temp_node("sys");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        sys(false, 1, false, port).await.unwrap();
        sys(false, 1, true, port).await.unwrap();

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/sys")),
            "sys command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }
}

#[cfg(test)]
mod config_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-config-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §146: the CLI config view reads v1 system + settings and writes via
    /// PATCH /settings, off the frozen legacy `/api/config` alias.
    #[tokio::test]
    async fn config_command_round_trips_v1_settings() {
        let (node, dir) = temp_node("roundtrip");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        // Read view.
        config(None, None, None, false, port).await.unwrap();
        config(None, None, None, true, port).await.unwrap();
        // Write path: rename via PATCH /settings.
        config(Some("renamed".into()), None, None, false, port)
            .await
            .unwrap();

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/config")),
            "config command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }
}

#[cfg(test)]
mod ping_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-ping-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §148: `tetherly ping` (no peer) measures RTT against v1 `/system`,
    /// off the frozen legacy `/api/health` alias.
    #[tokio::test]
    async fn ping_command_round_trips_v1_system() {
        let (node, dir) = temp_node("roundtrip");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        super::cmd_peers::ping(None, 2, false, port).await.unwrap();
        super::cmd_peers::ping(None, 1, true, port).await.unwrap();

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/health")),
            "ping command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }
}

#[cfg(test)]
mod peers_write_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-peersw-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §149: the peers write commands speak v1 device actions — block,
    /// unblock, alias, unpair, connect — off the frozen `/api/peers/*`
    /// aliases. Error paths still count legacy hits, so the diagnostics
    /// assertion covers them.
    #[tokio::test]
    async fn peers_write_commands_round_trip_v1_device_actions() {
        let (node, dir) = temp_node("roundtrip");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        let missing = "tdev_nooooooooooooooooooooooo";
        // Error paths (unknown device) — each leaves a route hit.
        let _ =
            super::cmd_peers::block(missing.to_string(), Some("spam".into()), false, port).await;
        let _ = super::cmd_peers::unblock(missing.to_string(), false, port).await;
        let _ = super::cmd_peers::alias(missing.to_string(), "x".into(), port).await;
        let _ = super::cmd_peers::unpair(missing.to_string(), port).await;
        let _ = super::cmd_peers::connect(missing.to_string(), None, false, port).await;

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/peers")),
            "peers write commands still hit legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }
}

#[cfg(test)]
mod metrics_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-metrics-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §153: `tetherly metrics` (+ `traffic` alias, `--reset`) reads and
    /// resets via v1 `/diagnostics/metrics`, off the frozen legacy
    /// `/api/metrics` aliases.
    #[tokio::test]
    async fn metrics_command_round_trips_v1() {
        let (node, dir) = temp_node("roundtrip");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        metrics(false, false, port).await.unwrap();
        metrics(false, true, port).await.unwrap();
        metrics(true, false, port).await.unwrap();
        metrics(true, true, port).await.unwrap();

        // v1 shape: the report mirrors the legacy fields the printer reads.
        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics/metrics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        assert!(v["total_tx_bytes"].is_u64());
        assert!(v["control"]["tx_bytes"].is_u64());
        assert!(v["messages"]["pings_sent"].is_u64());

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/metrics")),
            "metrics command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }

    /// §153: method allowlist — POST /diagnostics/metrics is 405 (reset is a
    /// PATCH), and the GET answers without the reset flag.
    #[tokio::test]
    async fn metrics_v1_method_matrix() {
        let (node, dir) = temp_node("matrix");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        let (code, resp) = tetherly_node::loopback_post(port, "/api/v1/diagnostics/metrics", b"{}")
            .await
            .unwrap();
        assert_eq!(code, 405, "POST must be 405: {resp:?}");

        let (code, _) = tetherly_node::loopback_get(port, "/api/v1/diagnostics/metrics")
            .await
            .unwrap();
        assert_eq!(code, 200);

        tetherly_node::set_port_api_token(port, None);
    }
}

#[cfg(test)]
mod dial_v1_tests {
    use super::*;

    fn temp_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cli-dial-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            Node::start(NodeConfig {
                data_dir: dir.clone(),
                loopback_only: true,
                ui_port: 0,
                ..NodeConfig::default()
            })
            .unwrap(),
            dir,
        )
    }

    /// §154: `tetherly dial` speaks v1 `POST /pairing/dial` — error paths
    /// (no target, bad addr) return 400 with the legacy wording, and no
    /// legacy `/api/dial` hit is left on the diagnostics snapshot.
    #[tokio::test]
    async fn dial_command_round_trips_v1() {
        let (node, dir) = temp_node("roundtrip");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        // No target at all → CLI-side bail before any HTTP.
        let err = dial(None, None, None, port).await.unwrap_err();
        assert!(err.to_string().contains("--addr"), "{err}");

        // Unreachable address → node refused (400 via v1).
        let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let err = dial(Some(addr), None, None, port).await.unwrap_err();
        assert!(err.to_string().contains("node refused dial"), "{err}");

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/diagnostics")
            .await
            .unwrap();
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
        let hits = v["legacy_routes"].as_array().unwrap();
        assert!(
            hits.iter().all(|h| !h["route"]
                .as_str()
                .unwrap_or_default()
                .starts_with("/api/dial")),
            "dial command still hits legacy routes: {hits:?}"
        );

        tetherly_node::set_port_api_token(port, None);
    }

    /// §154: method allowlist — GET /pairing/dial is 405 with Allow: POST.
    #[tokio::test]
    async fn dial_v1_method_matrix() {
        let (node, dir) = temp_node("matrix");
        let (port, _token) =
            tetherly_node::uihttp::bind_and_spawn_with_token(node.clone_handle(), 0)
                .await
                .unwrap();
        tetherly_node::set_port_api_token(
            port,
            Some(
                tetherly_node::apitoken::read(&dir)
                    .expect("api.token minted")
                    .to_string(),
            ),
        );

        let (code, resp) = tetherly_node::loopback_get(port, "/api/v1/pairing/dial")
            .await
            .unwrap();
        assert_eq!(code, 405, "GET dial must be 405: {resp:?}");
        let allow = String::from_utf8_lossy(&resp);
        assert!(allow.contains("POST"), "405 must advertise POST: {allow}");

        tetherly_node::set_port_api_token(port, None);
    }
}
