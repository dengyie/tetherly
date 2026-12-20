// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Node start, run loop, UI/listener spawning and shutdown.

use super::*;
use crate::events::{file_offered, peer_up, UiEvent};
use crate::lan::{bind_many, bind_many_optional, control_bind_addrs};
use crate::platform::{MemoryClip, SystemClip};
use crate::sidecar::{OverlaySource, OverlayStatus};
use crate::store::{
    load_action_policy, load_audio_routing_policy, load_bandwidth_profiles, load_battery_policy,
    load_bench_policy, load_camera_policy, load_clipboard_policy, load_focus_policy,
    load_gesture_map, load_handoff_inbox, load_handoff_policy, load_hotkeys_config,
    load_input_policy, load_local_actions, load_locator_policy, load_media_policy,
    load_microphone_policy, load_topology_layout, load_topology_policy, load_trust,
    load_virtual_display_policy,
};
use crate::telemetry::TrafficTelemetry;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU16, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use tetherly_core::frame::{ping, pong, CapsUpdate, InnerFrame};
use tetherly_core::liveness::Liveness;
use tetherly_core::ports::{Clip, Clock, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::{
    ancs_source_id, path_kind, AncsIngress, BatteryStateFrame, ClipHub, DeviceId, FileHub,
    FocusMode, FocusStateFrame, InputServer, MediaStateFrame, MemoryScreenSink, MemorySink,
    Notifier, NotifyHub, OpenAllowlist, PathKind, PlaybackState, PowerSource, ReplyView,
    ScreenAudioSyncStats, ScreenCodec, ScreenCursorStats, ScreenDamageTracker, ScreenLatencyReport,
    ScreenPlayoutMode, ScreenPlayoutStats, ScreenProbeStats, ScreenSender, ScreenSink,
    ScreenSource, ScreenStats, ScreenTuningReport, ScreenTwccStats, TcpLimiter,
};
use tetherly_net::dispatch::SessionEvent;
use tetherly_net::session::ActiveSession;
use tokio::sync::{broadcast, mpsc, watch, Mutex as AsyncMutex};
use tracing::{debug, info, warn};

/// Maximum number of LAN candidate IPs parsed from a peer's `lanips=` cap.
const MAX_LAN_PROMOTION_IPS: usize = 8;

/// Returns true when `ip` is a valid non-loopback, non-unspecified,
/// non-multicast, non-public-routable local LAN address suitable for overlay->LAN
/// promotion dialing (RFC1918 IPv4, IPv4 link-local outside EasyTier overlay,
/// or IPv6 ULA/unicast link-local).
pub(crate) fn is_valid_lan_promotion_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            !v4.is_loopback()
                && !v4.is_unspecified()
                && !v4.is_broadcast()
                && !v4.is_multicast()
                && !tetherly_core::bind::is_easytier_default_overlay(v4)
                && (v4.is_private() || v4.is_link_local())
        }
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            let first = v6.segments()[0];
            let is_ula = (first & 0xfe00) == 0xfc00;
            let is_link_local = (first & 0xffc0) == 0xfe80;
            is_ula || is_link_local
        }
    }
}

/// Parse, deduplicate, validate, and cap a peer-advertised `lanips=` list.
pub(crate) fn parse_valid_lan_promotion_ips(lan_ips_str: &str) -> Vec<std::net::IpAddr> {
    let mut out = Vec::new();
    for raw in lan_ips_str.split(',').take(32) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
            if is_valid_lan_promotion_ip(ip) && !out.contains(&ip) {
                out.push(ip);
                if out.len() >= MAX_LAN_PROMOTION_IPS {
                    break;
                }
            }
        }
    }
    out
}

impl Node {
    pub fn start(cfg: NodeConfig) -> Result<Self, crate::store::NodeStoreError> {
        Self::start_with_clock(cfg, Arc::new(SystemClock))
    }

    pub fn start_with_clock(
        cfg: NodeConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, crate::store::NodeStoreError> {
        cleanup_stale_old_binaries();
        let identity = crate::cred::load_or_create_identity(&cfg.data_dir)?;
        // File-send sources are daemon-owned inputs. Create and permission the
        // staging root before serving any UI or file listener.
        crate::store::ensure_private_dir(&crate::store::send_staging_dir(&cfg.data_dir))?;
        if let Err(e) = crate::store::ensure_updates_dir(&cfg.data_dir) {
            warn!(
                %e,
                "update staging directory init failed at startup; self-update will fail closed until secured"
            );
        }
        let trust = load_trust(&cfg.data_dir)?;
        let (events, _) = broadcast::channel(64);
        let (shutdown, _) = watch::channel(false);
        let (rescan_trigger, _) = broadcast::channel(16);
        let clip: Arc<dyn Clip> = if cfg.memory_clip {
            Arc::new(MemoryClip::new())
        } else {
            Arc::new(SystemClip)
        };
        let notifier: Arc<dyn Notifier> = if cfg.memory_notifier || cfg.memory_clip {
            Arc::new(crate::platform::MemoryNotifier::new())
        } else {
            Arc::new(crate::platform::SystemNotifier)
        };
        let bound_control = AtomicU16::new(cfg.control_port);
        let bound_file = AtomicU16::new(cfg.file_port);
        let bound_input = AtomicU16::new(cfg.input_port);
        let bound_screen = AtomicU16::new(cfg.screen_port);
        let bound_ui = AtomicU16::new(0);
        let ancs_source = ancs_source_id(&cfg.ancs_peripheral);
        let ancs = cfg.ancs.clone().map(|t| AncsIngress::new(t, clock.clone()));
        let screen_encode_codec = Some(Arc::new(crate::screen::NegotiatedCodec::new(
            cfg.screen_codec_h264,
            cfg.screen_bitrate_kbps.saturating_mul(1000),
            false,
        )));
        let screen_bitrate_auto = cfg.screen_bitrate_auto;
        let screen_fps = cfg.screen_fps;
        let screen_fps_auto = cfg.screen_fps_auto;
        let screen_scale_pct = cfg.screen_scale_pct;
        let screen_scale_auto = cfg.screen_scale_auto;
        let screen_profile = cfg.screen_profile;
        let screen_profile_auto = cfg.screen_profile_auto;
        let screen_qp_min = cfg.screen_qp_min;
        let screen_qp_max = cfg.screen_qp_max;
        let screen_matrix_mode = cfg.screen_matrix_mode;
        let screen_playout_mode = cfg.screen_playout_mode;
        let screen_cursor_mode = cfg.screen_cursor_mode;
        let screen_squelch_mode = cfg.screen_squelch_mode;
        let screen_fec_mode = cfg.screen_fec_mode;
        let screen_pacer_mode = cfg.screen_pacer_mode;
        let screen_trendline_mode = cfg.screen_trendline_mode;
        let screen_harq_mode = cfg.screen_harq_mode;
        let screen_twcc_mode = cfg.screen_twcc_mode;
        let screen_probe_mode = cfg.screen_probe_mode;
        let screen_sync_mode = cfg.screen_sync_mode;
        let screen_latency_mode = cfg.screen_latency_mode;
        let screen_tuning_mode = cfg.screen_tuning_mode;
        if let Some(sel) = &screen_encode_codec {
            sel.set_fps(screen_fps);
            sel.set_scale_pct(screen_scale_pct);
            sel.set_content_profile(screen_profile);
            if screen_qp_min != tetherly_core::SCREEN_QP_MIN_DEFAULT
                || screen_qp_max != tetherly_core::SCREEN_QP_MAX_DEFAULT
            {
                sel.set_qp_range(screen_qp_min, screen_qp_max);
            }
        }
        let (screen_source, screen_full_frame_codec): (
            Arc<dyn ScreenSource>,
            Option<Arc<dyn ScreenCodec>>,
        ) = match cfg.screen_source.clone() {
            Some(src) => (src, None),
            None => {
                // Production: real capture → downscale-only `ScaledSource` →
                // pixel-domain stages (damage/squelch, tile, motion, delta,
                // ROI, color) → deferred full-frame `screen_full_frame_codec`
                // fallback when no delta/tile/motion stage encoded the frame.
                let codec: Arc<dyn ScreenCodec> = match &screen_encode_codec {
                    Some(sel) => sel.clone(),
                    None => Arc::new(crate::screen::ZstdCodec::default()),
                };
                (
                    Arc::new(crate::screen::ScaledSource::new(
                        crate::screen::SystemSource::new(),
                        codec.clone(),
                    )),
                    Some(codec),
                )
            }
        };
        screen_source.set_fps(screen_fps);
        screen_source.set_scale_pct(screen_scale_pct);
        screen_source.set_content_profile(screen_profile);
        if screen_qp_min != tetherly_core::SCREEN_QP_MIN_DEFAULT
            || screen_qp_max != tetherly_core::SCREEN_QP_MAX_DEFAULT
        {
            screen_source.set_qp_range(screen_qp_min, screen_qp_max);
        }
        let initial_display_id = cfg.screen_display_id;
        let initial_displays = screen_source.displays();
        if initial_display_id != 0 {
            let _ = screen_source.switch_display(initial_display_id);
        }
        let screen_codec: Arc<dyn ScreenCodec> = cfg
            .screen_codec
            .clone()
            .unwrap_or_else(|| Arc::new(crate::screen::ZstdCodec::default()));
        let screen_codec_h264: Arc<dyn ScreenCodec> = Arc::new(crate::screen::H264Codec::new(
            cfg.screen_bitrate_kbps * 1000,
        ));
        // The observer always records what was presented, so the local UI and
        // CI can assert on the stream without a display.
        let screen_observer = MemoryScreenSink::new();
        // Production passes SystemSink; CI leaves it None and presents to the
        // observer itself (the same shared state), so snapshots stay live.
        let screen_sink: Arc<dyn ScreenSink> = cfg
            .screen_sink
            .clone()
            .unwrap_or_else(|| Arc::new(screen_observer.clone()));
        let input_real_sink = cfg.input_sink.clone();
        let resume = load_resume_table(&cfg.data_dir);
        let initial_overlay = if cfg.overlay.enabled && !cfg.overlay.extra_peers.is_empty() {
            OverlayStatus {
                present: true,
                local_ips: Vec::new(),
                peers: cfg
                    .overlay
                    .extra_peers
                    .iter()
                    .filter_map(|ep| match ep {
                        SocketAddr::V4(v4) => Some(*v4.ip()),
                        _ => None,
                    })
                    .collect(),
                source: OverlaySource::Manual,
            }
        } else {
            OverlayStatus::lan_only()
        };
        let persisted_name = crate::store::load_node_name(&cfg.data_dir);
        let node_name = Mutex::new(persisted_name.unwrap_or_else(|| cfg.name.clone()));
        let advertise = AtomicBool::new(cfg.advertise);
        let reconnect = AtomicBool::new(cfg.reconnect);
        let initial_blocked = crate::store::load_blocked(&cfg.data_dir);
        let initial_profiles = crate::store::load_profiles(&cfg.data_dir);
        let initial_auto_accept = crate::store::load_auto_accept_policy(&cfg.data_dir);
        let initial_clipboard_policy = load_clipboard_policy(&cfg.data_dir);
        let initial_handoff_policy = load_handoff_policy(&cfg.data_dir);
        let initial_handoff_inbox = load_handoff_inbox(&cfg.data_dir);
        let initial_media_policy = load_media_policy(&cfg.data_dir);
        let initial_battery_policy = load_battery_policy(&cfg.data_dir);
        let initial_locator_policy = load_locator_policy(&cfg.data_dir);
        let initial_local_actions = load_local_actions(&cfg.data_dir);
        let initial_action_policy = load_action_policy(&cfg.data_dir);
        let initial_focus_policy = load_focus_policy(&cfg.data_dir);
        let mut initial_topology_layout = load_topology_layout(&cfg.data_dir);
        if super::topology::apply_display_probe(
            &mut initial_topology_layout,
            super::topology::probe_local_display(),
        ) {
            tracing::info!(
                width = initial_topology_layout.display.width,
                height = initial_topology_layout.display.height,
                scale = initial_topology_layout.display.scale_factor,
                "topology: local display auto-detected (§221)"
            );
        }
        let initial_topology_policy = load_topology_policy(&cfg.data_dir);
        let initial_input_policy = load_input_policy(&cfg.data_dir);
        let initial_hotkeys_config = load_hotkeys_config(&cfg.data_dir);
        let initial_shelf = super::shelf::ShelfState::load(&cfg.data_dir);
        let initial_virtual_display_policy = load_virtual_display_policy(&cfg.data_dir);
        let initial_audio_routing_policy = load_audio_routing_policy(&cfg.data_dir);
        let initial_camera_policy = load_camera_policy(&cfg.data_dir);
        let initial_microphone_policy = load_microphone_policy(&cfg.data_dir);
        let initial_bench_policy = load_bench_policy(&cfg.data_dir);
        let initial_bandwidth_profiles = load_bandwidth_profiles(&cfg.data_dir);
        let initial_gesture_map = load_gesture_map(&cfg.data_dir);
        let initial_peer_names = crate::store::load_peer_names(&cfg.data_dir);
        let mut initial_relay_config = crate::store::load_relay_config(&cfg.data_dir);
        if cfg.relay.enabled || cfg.relay.addr.is_some() {
            initial_relay_config = cfg.relay.clone();
        }
        let initial_update_config = crate::store::load_update_config(&cfg.data_dir);
        let media_executor: Arc<dyn crate::runtime::media::MediaExecutor> =
            if cfg.memory_clip || cfg.memory_notifier || cfg.loopback_only {
                Arc::new(crate::runtime::media::NoopMediaExecutor)
            } else {
                Arc::new(crate::runtime::media::PlatformMediaExecutor)
            };
        let shared = Arc::new(Shared {
            identity,
            cfg,
            trust: Arc::new(Mutex::new(trust)),
            lockout: Arc::new(Mutex::new(LockoutTable::default())),
            tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
            clock,
            hubs: Mutex::new(Hubs {
                notify: NotifyHub::default(),
                clip: ClipHub::default(),
                files: FileHub::default(),
                resume,
            }),
            clip,
            pin: Mutex::new(None),
            events,
            sessions: AsyncMutex::new(HashMap::new()),
            input_out: Mutex::new(None),
            input_peer_down_evicted_gen: Mutex::new(None),
            input_out_ip: Mutex::new(None),
            input_out_peer: Mutex::new(None),
            preferred_roam_target: Mutex::new(None),
            input_reconnect_deadline: Mutex::new(None),
            input_buffered_frames: Mutex::new(VecDeque::with_capacity(64)),
            live: Mutex::new(HashMap::new()),
            peer_platforms: Mutex::new(HashMap::new()),
            session_meta: Mutex::new(HashMap::new()),
            bound_listen_addrs: Mutex::new(std::collections::HashSet::new()),
            overlay_peer_cache: Mutex::new(HashMap::new()),
            ping_waiters: Mutex::new(HashMap::new()),
            pending_out: Mutex::new(HashMap::new()),
            active_transfers: Mutex::new(HashMap::new()),
            in_flight_inbound: Mutex::new(std::collections::HashSet::new()),
            #[cfg(test)]
            test_chunk_idle_ms: AtomicU64::new(crate::runtime::files::TEST_CHUNK_IDLE_INERT_MS),
            deduplicated: Mutex::new(HashMap::new()),
            transfer_cancels: Mutex::new(HashMap::new()),
            transfer_stats: Mutex::new(TransferStats::default()),
            bound_control,
            bound_file,
            bound_input,
            bound_screen,
            bound_ui,
            input_seat: Mutex::new(None),
            input_sink: Mutex::new(MemorySink::default()),
            input_real_sink,
            input_engine: Mutex::new(InputServer::new(1, 1)),
            input_peer: Mutex::new(None),
            input_capture_active: AtomicBool::new(false),
            input_capture_spawning: AtomicBool::new(false),
            input_hook_control: Mutex::new(None),
            screen_out: AsyncMutex::new(None),
            screen_peer: Mutex::new(None),
            screen_engine: Mutex::new({
                let mut s = ScreenSender::with_fps(screen_fps);
                s.set_scale_pct(screen_scale_pct);
                s.set_content_profile(screen_profile);
                if screen_qp_min != tetherly_core::SCREEN_QP_MIN_DEFAULT
                    || screen_qp_max != tetherly_core::SCREEN_QP_MAX_DEFAULT
                {
                    s.set_qp_range(screen_qp_min, screen_qp_max);
                }
                s.set_matrix_mode(screen_matrix_mode);
                s.matrix_coordinator_mut().set_auto_fps(screen_fps_auto);
                s.matrix_coordinator_mut().set_auto_scale(screen_scale_auto);
                s.set_squelch_mode(screen_squelch_mode);
                s.set_fec_mode(screen_fec_mode);
                s.set_pacer_mode(screen_pacer_mode);
                s.set_trendline_mode(screen_trendline_mode);
                s.set_harq_mode(screen_harq_mode);
                s.set_twcc_mode(screen_twcc_mode);
                s.set_probe_mode(screen_probe_mode);
                s.set_sync_mode(screen_sync_mode);
                s.set_latency_mode(screen_latency_mode);
                s.set_tuning_mode(screen_tuning_mode);
                s.set_displays(initial_displays.clone());
                if initial_display_id != 0 {
                    let _ = s.switch_display(initial_display_id, 0);
                }
                s
            }),
            screen_source,
            screen_observer: Mutex::new(screen_observer),
            screen_embedded_viewer: AtomicBool::new(false),
            screen_frame_notify: Arc::new(tokio::sync::Notify::new()),
            screen_frame_gen: AtomicU64::new(0),
            screen_last_rx_codec_tag: AtomicU8::new(0),
            screen_ctl: AsyncMutex::new(None),
            screen_codec,
            screen_codec_h264,
            screen_encode_codec,
            screen_full_frame_codec: std::sync::RwLock::new(screen_full_frame_codec),
            screen_bitrate_auto,
            screen_bitrate_applied: std::sync::atomic::AtomicBool::new(false),
            screen_fps_auto,
            screen_fps_applied: std::sync::atomic::AtomicBool::new(false),
            screen_scale_auto,
            screen_scale_applied: std::sync::atomic::AtomicBool::new(false),
            screen_profile_auto,
            screen_profile_applied: std::sync::atomic::AtomicBool::new(false),
            screen_sink,
            screen_interval: Mutex::new(ScreenIntervalTracker::new()),
            screen_rx_stats: Mutex::new(ScreenStats::default()),
            screen_playout_mode: Mutex::new(screen_playout_mode),
            screen_playout_stats: Mutex::new(ScreenPlayoutStats {
                mode: screen_playout_mode,
                target_delay_us: match screen_playout_mode {
                    ScreenPlayoutMode::Adaptive => {
                        tetherly_core::SCREEN_PLAYOUT_ADAPTIVE_BASE_DELAY_US
                    }
                    ScreenPlayoutMode::ZeroLatency => tetherly_core::SCREEN_PLAYOUT_MIN_DELAY_US,
                    ScreenPlayoutMode::Smooth => tetherly_core::SCREEN_PLAYOUT_SMOOTH_BASE_DELAY_US,
                },
                current_jitter_us: 0,
                buffered_frames: 0,
                played_frames: 0,
                dropped_late_frames: 0,
                dropped_overflow_frames: 0,
                custom_delay: false,
            }),
            screen_cursor_mode: Mutex::new(screen_cursor_mode),
            screen_cursor_stats: Mutex::new(ScreenCursorStats::default()),
            screen_squelch_mode: Mutex::new(screen_squelch_mode),
            screen_fec_mode: Mutex::new(screen_fec_mode),
            screen_pacer_mode: Mutex::new(screen_pacer_mode),
            screen_trendline_mode: Mutex::new(screen_trendline_mode),
            screen_harq_mode: Mutex::new(screen_harq_mode),
            screen_twcc_mode: Mutex::new(screen_twcc_mode),
            screen_twcc_stats: Mutex::new(ScreenTwccStats {
                mode: screen_twcc_mode,
                ..Default::default()
            }),
            screen_probe_mode: Mutex::new(screen_probe_mode),
            screen_probe_stats: Mutex::new(ScreenProbeStats {
                mode: screen_probe_mode,
                ..Default::default()
            }),
            screen_sync_mode: Mutex::new(screen_sync_mode),
            screen_sync_stats: Mutex::new(ScreenAudioSyncStats {
                mode: screen_sync_mode,
                ..Default::default()
            }),
            screen_latency_mode: Mutex::new(screen_latency_mode),
            screen_latency_stats: Mutex::new(ScreenLatencyReport {
                mode: screen_latency_mode.as_str().to_string(),
                ..Default::default()
            }),
            screen_tuning_mode: Mutex::new(screen_tuning_mode),
            screen_tuning_stats: Mutex::new(ScreenTuningReport {
                mode: screen_tuning_mode.as_str().to_string(),
                ..Default::default()
            }),
            screen_recording: Mutex::new(None),
            screen_peer_recording: std::sync::atomic::AtomicBool::new(false),
            screen_start_refused: std::sync::atomic::AtomicBool::new(false),
            screen_start_ticket: std::sync::atomic::AtomicU64::new(0),
            screen_start_lock: AsyncMutex::new(()),
            screen_playback: Mutex::new(None),
            screen_last_frame: Mutex::new(None),
            screen_last_h264: Mutex::new(std::collections::VecDeque::new()),
            screen_last_h264_idr: Mutex::new(None),
            screen_h264_discontinuity: AtomicBool::new(false),
            screen_h264_gen: AtomicU64::new(0),
            screen_h264_notify: Arc::new(tokio::sync::Notify::new()),
            screen_h264_consumer_last_ms: AtomicU64::new(0),
            screen_h264_last_keyframe_request_ms: AtomicU64::new(0),
            screen_remote_displays: Mutex::new(None),
            screen_active_display_rect: Mutex::new(None),
            screen_snapshot_count: AtomicU64::new(0),
            screen_watermark: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenWatermarkConfig::default(),
            )),
            screen_watermark_frames: AtomicU64::new(0),
            screen_peer_watermark_enforced: AtomicBool::new(false),
            screen_annotations: std::sync::Arc::new(std::sync::RwLock::new(Vec::new())),
            screen_whiteboard: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::WhiteboardHistory::default(),
            )),
            screen_whiteboard_undo_count: AtomicU64::new(0),
            screen_whiteboard_redo_count: AtomicU64::new(0),
            screen_laser_pointer: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_roi: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenRoi::default(),
            )),
            screen_roi_updates: AtomicU64::new(0),
            screen_color_mode: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenColorConfig::default(),
            )),
            screen_color_updates: AtomicU64::new(0),
            screen_delta_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenDeltaConfig::default(),
            )),
            screen_delta_frames_sent: AtomicU64::new(0),
            screen_delta_keyframes_sent: AtomicU64::new(0),
            screen_delta_frames_received: AtomicU64::new(0),
            screen_delta_keyframes_received: AtomicU64::new(0),
            screen_delta_saved_bytes: AtomicU64::new(0),
            screen_delta_counter: AtomicU64::new(0),
            screen_receiver_canvas: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_receiver_back_buffer: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_quality_metric_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenQualityMetricConfig::default(),
            )),
            screen_quality_metric_state: std::sync::Arc::new(std::sync::RwLock::new(
                ScreenQualityMetricState::default(),
            )),
            screen_metric_counter: AtomicU64::new(0),
            screen_metric_ref_frame: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_metric_admission: Arc::new(tokio::sync::Semaphore::new(2)),
            screen_qoe_controller: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenQoeController::default(),
            )),
            screen_pir_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenPirConfig::default(),
            )),
            screen_pir_sweeps_completed: AtomicU64::new(0),
            screen_pir_slices_sent: AtomicU64::new(0),
            screen_pir_current_band: AtomicU8::new(0),
            screen_pir_active_sweep: AtomicBool::new(false),
            screen_ltr_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenLtrConfig::default(),
            )),
            screen_ltr_current_seq: AtomicU64::new(0),
            screen_ltr_anchors_established: AtomicU64::new(0),
            screen_ltr_recoveries_requested: AtomicU64::new(0),
            screen_ltr_recoveries_completed: AtomicU64::new(0),
            screen_ltr_saved_burst_bytes: AtomicU64::new(0),
            screen_ltr_recovery_pending: AtomicBool::new(false),
            screen_sender_ltr_canvas: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_receiver_ltr_canvas: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_svc_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenSvcConfig::default(),
            )),
            screen_svc_t0_frames_sent: AtomicU64::new(0),
            screen_svc_t1_frames_sent: AtomicU64::new(0),
            screen_svc_t1_frames_dropped: AtomicU64::new(0),
            screen_svc_saved_bytes: AtomicU64::new(0),
            screen_sender_t0_canvas: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_receiver_t0_canvas: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_motion_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenMotionConfig::default(),
            )),
            screen_motion_frames_sent: AtomicU64::new(0),
            screen_motion_fallback_frames_sent: AtomicU64::new(0),
            screen_motion_saved_bytes: AtomicU64::new(0),
            screen_sender_motion_canvas: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_tile_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTileConfig::default(),
            )),
            screen_tile_frames_sent: AtomicU64::new(0),
            screen_tile_dirty_tiles_sent: AtomicU64::new(0),
            screen_tile_skipped_count: AtomicU64::new(0),
            screen_tile_saved_bytes: AtomicU64::new(0),
            screen_sender_tile_canvas: std::sync::Arc::new(std::sync::RwLock::new(None)),
            screen_tile_cache_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTileCacheConfig::default(),
            )),
            screen_tile_cache_dict: std::sync::Arc::new(Mutex::new(
                tetherly_core::ScreenTileDictionary::new(
                    tetherly_core::SCREEN_TILE_CACHE_DEFAULT_MAX_ENTRIES,
                ),
            )),
            screen_tile_cache_receiver: std::sync::Arc::new(Mutex::new(vec![
                None;
                tetherly_core::SCREEN_TILE_CACHE_DEFAULT_MAX_ENTRIES
                    as usize
            ])),
            screen_tile_cache_hits: AtomicU64::new(0),
            screen_tile_cache_misses: AtomicU64::new(0),
            screen_tile_cache_saved_bytes: AtomicU64::new(0),
            screen_focus_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenFocusConfig::default(),
            )),
            screen_focus_tiles_sent: AtomicU64::new(0),
            screen_focus_peripheral_sent: AtomicU64::new(0),
            screen_focus_peripheral_skipped: AtomicU64::new(0),
            screen_focus_saved_bytes: AtomicU64::new(0),
            screen_tile_palette_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTilePaletteConfig::default(),
            )),
            screen_tile_palette_solid_count: AtomicU64::new(0),
            screen_tile_palette_bilevel_count: AtomicU64::new(0),
            screen_tile_palette_palette_count: AtomicU64::new(0),
            screen_tile_palette_truecolor_count: AtomicU64::new(0),
            screen_tile_palette_saved_bytes: AtomicU64::new(0),
            screen_tile_predict_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTilePredictConfig::default(),
            )),
            screen_tile_predict_tiles_count: AtomicU64::new(0),
            screen_tile_predict_saved_bytes: AtomicU64::new(0),
            screen_tile_present_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTilePresentConfig::default(),
            )),
            screen_tile_present_committed_txs: AtomicU64::new(0),
            screen_tile_present_swapped_frames: AtomicU64::new(0),
            screen_tile_present_torn_prevented: AtomicU64::new(0),
            screen_tile_present_total_latency_us: AtomicU64::new(0),
            screen_tile_nack_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTileNackConfig::default(),
            )),
            screen_tile_resend_buffer: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTileResendBuffer::default(),
            )),
            screen_tile_nack_requests_sent: AtomicU64::new(0),
            screen_tile_nack_tiles_retransmitted: AtomicU64::new(0),
            screen_tile_nack_degraded_commits: AtomicU64::new(0),
            screen_tile_saliency_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTileSaliencyConfig::default(),
            )),
            screen_tile_saliency_critical_tiles: AtomicU64::new(0),
            screen_tile_saliency_normal_tiles: AtomicU64::new(0),
            screen_tile_saliency_background_tiles: AtomicU64::new(0),
            screen_tile_saliency_background_skipped: AtomicU64::new(0),
            screen_tile_lod_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTileLodConfig::default(),
            )),
            screen_tile_lod0_tiles: AtomicU64::new(0),
            screen_tile_lod1_tiles: AtomicU64::new(0),
            screen_tile_lod2_tiles: AtomicU64::new(0),
            screen_tile_lod_bytes_saved: AtomicU64::new(0),
            screen_tile_batch_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTileBatchConfig::default(),
            )),
            screen_tile_batches_sent: AtomicU64::new(0),
            screen_tile_chunks_sent: AtomicU64::new(0),
            screen_tile_batch_bytes_total: AtomicU64::new(0),
            screen_tile_batch_pacing_pauses: AtomicU64::new(0),
            screen_tile_batch_receiver_state: Mutex::new(None),
            screen_tile_motion_config: std::sync::Arc::new(std::sync::RwLock::new(
                tetherly_core::ScreenTileMotionConfig::default(),
            )),
            screen_tile_motion_tiles_sent: AtomicU64::new(0),
            screen_tile_motion_fallback_tiles_sent: AtomicU64::new(0),
            screen_tile_motion_bytes_saved: AtomicU64::new(0),
            screen_annotation_count: AtomicU64::new(0),
            screen_laser_updates: AtomicU64::new(0),
            screen_client_out: AsyncMutex::new(None),
            screen_active_display_id: AtomicU8::new(initial_display_id),
            screen_displays: Mutex::new(initial_displays),
            screen_display_switches_count: AtomicU64::new(0),
            screen_last_display_switch_us: AtomicU64::new(0),
            screen_privacy_enabled: AtomicBool::new(false),
            screen_privacy_lock_input: AtomicBool::new(false),
            screen_privacy_blanking_method: Mutex::new("virtual_overlay".to_string()),
            screen_privacy_last_change_us: AtomicU64::new(0),
            screen_damage_tracker: Mutex::new(ScreenDamageTracker::new()),
            screen_prev_frame: Mutex::new(None),
            screen_encode_thread: std::sync::Mutex::new(String::new()),
            screen_inline_encode_thread: std::sync::Mutex::new(String::new()),
            file_admission: Arc::new(Semaphore::new(FILE_HANDLER_LIMIT)),
            handshake_admission: Arc::new(tokio::sync::Semaphore::new(HANDSHAKE_ADMISSION_LIMIT)),
            shutdown,
            requested_exit_code: AtomicI32::new(0),
            overlay: Mutex::new(initial_overlay),
            ancs: Mutex::new(ancs),
            ancs_source,
            allowlist: Mutex::new(OpenAllowlist::default()),
            started_at: std::time::Instant::now(),
            node_name,
            advertise,
            reconnect,
            advertise_stop: Mutex::new(None),
            telemetry: Arc::new(TrafficTelemetry::new()),
            local_caps: Mutex::new({
                let mut s = std::collections::HashSet::new();
                s.insert("notify".to_string());
                s.insert("clip".to_string());
                s.insert("file".to_string());
                s.insert("input".to_string());
                s.insert("screen".to_string());
                // v0.3.0: understands `RemoteDragPull` (native receive drag).
                s.insert(tetherly_core::drag::DRAG_PULL_CAP.to_string());
                // v0.3.3: drag handoff sends folders (as tar bundles).
                s.insert(tetherly_core::drag::DRAG_DIR_CAP.to_string());
                // v0.4.5: multi-hop drag handoff and relay routing.
                s.insert(tetherly_core::drag::DRAG_HOP_CAP.to_string());
                // v0.4.1: receives digest-trailer (streamed) transfers.
                s.insert(tetherly_core::FILE_STREAM_CAP.to_string());
                s.insert(tetherly_core::FILE_KEY_CAP.to_string());
                s.insert(tetherly_core::IK_CONFIRM_CAP.to_string());
                s.insert("handoff".to_string());
                s.insert("media".to_string());
                s.insert("power".to_string());
                s
            }),
            blocked: Mutex::new(initial_blocked),
            blocked_version: AtomicU64::new(0),
            screen_streaming_active: AtomicBool::new(false),
            auto_accept_trusted: AtomicBool::new(initial_auto_accept.enabled),
            auto_accepted_count: AtomicU64::new(0),
            discovered: Mutex::new(HashMap::new()),
            rescan_trigger,
            opener: Mutex::new(Arc::new(crate::platform::SystemOpener)),
            notifier: Mutex::new(notifier),
            notify_config: Mutex::new(NotifyBannerConfig::default()),
            notify_dispatched_count: AtomicU64::new(0),
            notify_suppressed_count: AtomicU64::new(0),
            sys_probe: Mutex::new(Arc::new(crate::platform::PlatformSysProbe)),
            heartbeat_config: Mutex::new(HeartbeatConfig::default()),
            link_trackers: Mutex::new(HashMap::new()),
            reconnect_wake: tokio::sync::Notify::new(),
            screen_pump_wake: Arc::new(tokio::sync::Notify::new()),
            reverse_dwell_wake: tokio::sync::Notify::new(),
            lan_promotions: Default::default(),
            audit_engine: Mutex::new(AuditEngine::new(500)),
            message_engine: Mutex::new(MessageEngine::new(200)),
            outbox_engine: Mutex::new(OutboxEngine::new(200)),
            profiles: Mutex::new(initial_profiles),
            auto_accept_policy: Mutex::new(initial_auto_accept),
            clipboard_policy: Mutex::new(initial_clipboard_policy),
            clip_auto_synced_out_count: AtomicU64::new(0),
            clip_auto_synced_in_count: AtomicU64::new(0),
            clip_sensitive_blocked_count: AtomicU64::new(0),
            last_auto_sync_hash: Mutex::new(None),
            last_clip_token: Mutex::new(None),
            clipboard_send_lock: AsyncMutex::new(()),
            clipboard_delivery: Mutex::new(
                crate::runtime::clipboard::ClipboardDeliveryState::default(),
            ),
            handoff_policy: Mutex::new(initial_handoff_policy),
            handoff_inbox: Mutex::new(initial_handoff_inbox),
            handoff_limiter: Mutex::new(tetherly_core::HandoffLimiter::default()),
            media_limiter: Mutex::new(tetherly_core::MediaLimiter::default()),
            handoff_seq: AtomicU64::new(0),
            media_policy: Mutex::new(initial_media_policy),
            local_media_state: Mutex::new(MediaStateFrame {
                player_id: "default".into(),
                state: PlaybackState::Stopped,
                title: String::new(),
                artist: String::new(),
                album: String::new(),
                position_ms: 0,
                duration_ms: 0,
                volume_percent: 70,
                muted: false,
                can_play: true,
                can_pause: false,
                can_go_next: true,
                can_go_previous: true,
                can_seek: true,
                timestamp_ms: 0,
            }),
            media_executor: Mutex::new(media_executor),
            peer_media_states: Mutex::new(HashMap::new()),
            media_cmd_seq: AtomicU64::new(0),
            battery_policy: Mutex::new(initial_battery_policy),
            local_battery_state: Mutex::new(BatteryStateFrame {
                battery_level: 100,
                is_charging: false,
                power_source: PowerSource::Battery,
                battery_saver: false,
                health_percent: None,
                timestamp_ms: 0,
            }),
            peer_battery_states: Mutex::new(HashMap::new()),
            locator_policy: Mutex::new(initial_locator_policy),
            active_locate_ring: Mutex::new(None),
            peer_last_locate_req_ms: Mutex::new(HashMap::new()),
            locate_req_seq: AtomicU64::new(0),
            local_actions: Mutex::new(initial_local_actions),
            action_policy: Mutex::new(initial_action_policy),
            peer_remote_actions: Mutex::new(HashMap::new()),
            peer_last_action_trigger_ms: Mutex::new(HashMap::new()),
            action_trigger_seq: AtomicU64::new(0),
            action_results_cache: Mutex::new(VecDeque::with_capacity(100)),
            focus_policy: Mutex::new(initial_focus_policy),
            local_focus_state: Mutex::new(FocusStateFrame {
                enabled: false,
                mode: FocusMode::Dnd,
                expires_ms: None,
                reason: None,
                timestamp_ms: 0,
            }),
            peer_focus_states: Mutex::new(HashMap::new()),
            topology_layout: Mutex::new(initial_topology_layout),
            topology_policy_enabled: AtomicBool::new(initial_topology_policy.enabled),
            topology_policy: Mutex::new(initial_topology_policy),
            peer_topologies: Mutex::new(HashMap::new()),
            topology_last_seen_rev: Mutex::new(HashMap::new()),
            topology_unlink_suppress: Mutex::new(HashMap::new()),
            topology_broadcast_lock: Arc::new(AsyncMutex::new(())),
            peer_names: Mutex::new(initial_peer_names),
            cursor_last_pos: Mutex::new((0, 0)),
            input_policy_enabled: AtomicBool::new(initial_input_policy.enabled),
            input_allow_inbound: AtomicBool::new(initial_input_policy.allow_inbound_control),
            input_lock_mode_both: AtomicBool::new(
                initial_input_policy.lock_mode == crate::store::InputLockMode::Both,
            ),
            input_crossing_modifier: AtomicU8::new(initial_input_policy.crossing_modifier.as_u8()),
            input_policy: Mutex::new(initial_input_policy),
            input_policy_version: AtomicU64::new(0),
            active_input_tunnel: Mutex::new(None),
            input_manual_lock_state: AtomicU64::new(0),
            input_fullscreen_locked: AtomicBool::new(false),
            last_fullscreen_toast_ms: AtomicU64::new(0),
            input_wheel_rem: Mutex::new((0.0, 0.0)),
            rd_wheel_rem: Mutex::new((0.0, 0.0)),
            hotkeys_config: Mutex::new(initial_hotkeys_config),
            hotkey_peer_slots: Mutex::new(Vec::new()),
            remote_session: Mutex::new(None),
            remote_session_keymap: Mutex::new(None),
            remote_session_auto_allowed: std::sync::atomic::AtomicBool::new(false),
            remote_session_input: Mutex::new(None),
            remote_session_starting: std::sync::atomic::AtomicBool::new(false),
            pending_reverse_mirror: Mutex::new(None),
            reverse_mirror_notify: tokio::sync::Notify::new(),
            remote_session_preset: Mutex::new(None),
            screen_last_error: Mutex::new(None),
            session_heartbeat_paused: std::sync::atomic::AtomicBool::new(false),
            gesture_swipe_last_ignored_ms: std::sync::atomic::AtomicU64::new(0),
            gesture_sticky_chord: Mutex::new(
                tetherly_core::gesture_map::StickyChordState::default(),
            ),
            gesture_map: Mutex::new(initial_gesture_map),
            screen_seq_trace: Mutex::new(Vec::new()),
            input_trace: Mutex::new(VecDeque::with_capacity(super::input::INPUT_TRACE_CAP)),
            screen_channel_gen: std::sync::atomic::AtomicU64::new(0),
            screen_client_gen: std::sync::atomic::AtomicU64::new(0),
            screen_session_gen: std::sync::atomic::AtomicU64::new(0),
            screen_registration: AsyncMutex::new(()),
            input_client_task: Mutex::new(HashMap::new()),
            input_dialing: std::sync::atomic::AtomicBool::new(false),
            input_attach_kick_at: Mutex::new(None),
            input_attaching: std::sync::atomic::AtomicBool::new(false),
            last_auto_reverse: Mutex::new(None),
            reverse_arm_since: Mutex::new(None),
            reverse_last_tick: Mutex::new(None),
            reverse_pinned_touch: Mutex::new(None),
            reverse_zone_dirty: std::sync::atomic::AtomicBool::new(false),
            reverse_local_owner: std::sync::atomic::AtomicBool::new(false),
            input_rx_applied: std::sync::atomic::AtomicU64::new(0),
            input_rx_dropped: std::sync::atomic::AtomicU64::new(0),
            input_rx_buttons: std::sync::atomic::AtomicU64::new(0),
            input_rx_wheel: std::sync::atomic::AtomicU64::new(0),
            input_rx_keys: std::sync::atomic::AtomicU64::new(0),
            input_rx_moves_coalesced: std::sync::atomic::AtomicU64::new(0),
            input_rx_burst_max: std::sync::atomic::AtomicU64::new(0),
            input_apply_last_us: std::sync::atomic::AtomicU64::new(0),
            input_apply_max_us: std::sync::atomic::AtomicU64::new(0),
            input_tx_moves_coalesced: std::sync::atomic::AtomicU64::new(0),
            input_capture_coalesced: std::sync::atomic::AtomicU64::new(0),
            input_tx_last_activity_ms: std::sync::atomic::AtomicU64::new(0),
            input_tx_buttons: std::sync::atomic::AtomicU64::new(0),
            reverse_move_accum_px: std::sync::atomic::AtomicI64::new(0),
            roaming_own_crossing: std::sync::atomic::AtomicBool::new(false),
            reverse_last_move: Mutex::new(None),
            reverse_last_pos: Mutex::new(None),
            rt_handle: Mutex::new(tokio::runtime::Handle::try_current().ok()),
            virtual_display_policy: Mutex::new(initial_virtual_display_policy),
            active_virtual_display: Mutex::new(None),
            audio_routing_policy: Mutex::new(initial_audio_routing_policy),
            active_audio_routing: Mutex::new(None),
            camera_policy: Mutex::new(initial_camera_policy),
            active_camera: Mutex::new(None),
            microphone_policy: Mutex::new(initial_microphone_policy),
            active_microphone: Mutex::new(None),
            bench_policy: Mutex::new(initial_bench_policy),
            active_bench: Mutex::new(None),
            last_bench_report: Mutex::new(None),
            bandwidth_profiles: Mutex::new(initial_bandwidth_profiles),
            drag_controller: Mutex::new(DragController::new()),
            drag_target: Mutex::new(DragTarget::new()),
            pending_drag_drops: Mutex::new(HashMap::new()),
            transfer_drag_ids: Mutex::new(HashMap::new()),
            drag_handoff: Mutex::new(Default::default()),
            native_drag: Mutex::new(Default::default()),
            shelf: Mutex::new(initial_shelf),
            tray_owner: Mutex::new(tetherly_api::TrayOwner::Daemon),
            tray_keepalive: Mutex::new(None),
            tray_sse_seen: std::sync::atomic::AtomicBool::new(false),
            active_tray_sse: std::sync::atomic::AtomicUsize::new(0),
            reconcile_listeners_lock: AsyncMutex::new(()),
            bound_listener_handles: Mutex::new(HashMap::new()),
            relay_config: Mutex::new(initial_relay_config),
            relay_status: Mutex::new(RelayRuntimeStatus::default()),
            relay_notify: Arc::new(tokio::sync::Notify::new()),
            relay_synth_seq: AtomicU32::new(1),
            airplay: Arc::new(crate::airplay::AirPlayManager::new()),
            airplay_binary_override: Mutex::new(None),
            update_config: Mutex::new(initial_update_config),
            update_state: Mutex::new(UpdateRuntimeState::default()),
            update_notify: Arc::new(tokio::sync::Notify::new()),
        });
        if shared.input_real_sink.is_some() {
            let weak = Arc::downgrade(&shared);
            crate::platform::set_input_degraded_callback(Arc::new(move |degraded| {
                if let Some(shared) = weak.upgrade() {
                    let _ = shared.events.send(UiEvent::InputInjectHealthChanged {
                        degraded,
                        timestamp_ms: shared.clock.unix_ms(),
                    });
                }
            }));
        }
        Ok(Self { shared })
    }

    pub fn emit(&self, ev: UiEvent) {
        let _ = self.shared.events.send(ev);
    }

    /// Subscribe to the shutdown signal.
    pub fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.shared.shutdown.subscribe()
    }

    pub fn requested_exit_code(&self) -> i32 {
        self.shared.requested_exit_code.load(Ordering::SeqCst)
    }

    pub fn clone_handle(&self) -> Self {
        Self {
            shared: self.shared.clone(),
        }
    }

    pub async fn run(&self) -> anyhow::Result<()> {
        self.spawn_listeners().await?;
        if self.shared.cfg.ui_port != 0 {
            // Bind before returning so the port is real the moment `run()`
            // reports the node up; `tetherly pin` reaches it via this port.
            self.spawn_ui().await.map_err(|e| {
                anyhow::anyhow!("ui port {} unavailable: {e}", self.shared.cfg.ui_port)
            })?;
        }
        // Pinned-dwell heartbeat: completes the reverse-takeover dwell while
        // the OS stops reporting moves on a clamped edge push (v0.2.25).
        self.spawn_reverse_pinned_heartbeat();
        info!(
            device_id = %self.shared.identity.device_id(),
            "node running"
        );
        let mut stop = self.shared.shutdown.subscribe();
        while !*stop.borrow() {
            if stop.changed().await.is_err() {
                break;
            }
        }
        info!(
            device_id = %self.shared.identity.device_id(),
            "node shutdown complete"
        );
        Ok(())
    }

    /// Bind and serve the loopback UI API, recording the port actually bound (a
    /// `cfg.ui_port` of 0 resolves to an ephemeral one). Callers that need the
    /// UI before `run()` — integration tests driving `/api/pin` — call this
    /// directly; `run()` calls it when a concrete port is configured.
    pub async fn spawn_ui(&self) -> std::io::Result<u16> {
        let (bound, token) =
            crate::uihttp::bind_and_spawn_with_token(self.clone_handle(), self.shared.cfg.ui_port)
                .await?;
        self.shared.bound_ui.store(bound, Ordering::SeqCst);
        // §146: in-process loopback clients (tray drag/drop, dashboard
        // launcher) authenticate with the per-port entry minted here. The
        // process global stays untouched — it is the CLI's fallback for
        // foreign daemons, and every spawn overwriting it raced concurrent
        // callers (§124 401 flakes).
        let token = token.map(|t| t.to_string());
        tetherly_loopback::set_port_api_token(bound, token);
        Ok(bound)
    }

    pub async fn spawn_listeners(&self) -> anyhow::Result<()> {
        let addrs = if self.shared.cfg.loopback_only {
            vec![SocketAddr::from((
                [127, 0, 0, 1],
                self.shared.cfg.control_port,
            ))]
        } else {
            control_bind_addrs(self.shared.cfg.control_port)
        };
        let listeners = bind_many(&addrs).await?;
        if let Some(first) = listeners.first() {
            self.shared
                .bound_control
                .store(first.local_addr()?.port(), Ordering::SeqCst);
        }

        macro_rules! data_listeners {
            ($port:expr, $bound:expr) => {{
                let port = $port;
                let addrs = if self.shared.cfg.loopback_only {
                    vec![SocketAddr::from(([127, 0, 0, 1], port))]
                } else {
                    control_bind_addrs(port)
                };
                let ls = bind_many_optional(&addrs).await;
                if let Some(a) = ls.first().and_then(|l| l.local_addr().ok()) {
                    $bound.store(a.port(), Ordering::SeqCst);
                }
                ls
            }};
        }
        let file_listeners = data_listeners!(self.shared.cfg.file_port, self.shared.bound_file);
        let input_listeners = data_listeners!(self.shared.cfg.input_port, self.shared.bound_input);
        let screen_listeners =
            data_listeners!(self.shared.cfg.screen_port, self.shared.bound_screen);

        // One startup line per address left out of the LAN set, so a user whose
        // only path is a CGNAT overlay (Tailscale/NetBird) can see why nothing
        // was discovered instead of guessing.
        crate::lan::log_skipped_interfaces();
        if self.is_advertise_enabled() {
            self.advertise_mdns();
        }
        self.spawn_discovery_browser();
        if self.shared.cfg.overlay.enabled {
            self.spawn_overlay();
        } else {
            self.spawn_lan_listener_reconcile();
        }
        self.spawn_relay();
        self.cleanup_old_update_caches();
        self.spawn_updater();
        self.spawn_reconnect();
        self.spawn_clipboard_auto_sync();
        self.spawn_stale_temp_sweep();

        {
            let mut bound = self
                .shared
                .bound_listen_addrs
                .lock()
                .expect("bound_listen_addrs");
            for l in listeners
                .iter()
                .chain(file_listeners.iter())
                .chain(input_listeners.iter())
                .chain(screen_listeners.iter())
            {
                if let Ok(a) = l.local_addr() {
                    bound.insert(a);
                }
            }
        }

        for l in listeners {
            let addr = l.local_addr().ok();
            let handle =
                node_accept_loop(self.clone_handle(), l, "control", |node, s, a| async move {
                    node.accept_one(s, a).await
                });
            self.record_listener_handle(addr, handle);
        }
        for l in file_listeners {
            let addr = l.local_addr().ok();
            let handle =
                node_file_accept_loop(self.clone_handle(), l, "file", |node, s, a| async move {
                    node.accept_file_or_reverse_pull(s, a).await
                });
            self.record_listener_handle(addr, handle);
        }
        for l in input_listeners {
            let addr = l.local_addr().ok();
            let handle =
                node_accept_loop(self.clone_handle(), l, "input", |node, s, a| async move {
                    node.accept_input(s, a).await
                });
            self.record_listener_handle(addr, handle);
        }
        for l in screen_listeners {
            let addr = l.local_addr().ok();
            let handle =
                node_accept_loop(self.clone_handle(), l, "screen", |node, s, a| async move {
                    node.accept_screen(s, a).await
                });
            self.record_listener_handle(addr, handle);
        }
        Ok(())
    }

    pub(super) fn record_bound_listener(&self, addr: SocketAddr) {
        self.shared
            .bound_listen_addrs
            .lock()
            .expect("bound_listen_addrs")
            .insert(addr);
    }

    pub(super) fn record_listener_handle(
        &self,
        addr: Option<SocketAddr>,
        handle: tokio::task::AbortHandle,
    ) {
        if let Some(addr) = addr {
            if let Some(prev) = self
                .shared
                .bound_listener_handles
                .lock()
                .expect("bound_listener_handles")
                .insert(addr, handle)
            {
                prev.abort();
            }
        }
    }

    pub(super) fn build_local_caps_frame(&self) -> Option<InnerFrame> {
        let file_port = self.file_port();
        let input_port = self.input_port();
        let screen_port = self.screen_port();
        let mut initial_caps: Vec<String> = {
            let local = self.shared.local_caps.lock().expect("local_caps");
            let mut list: Vec<String> = local.iter().cloned().collect();
            list.sort();
            list
        };
        initial_caps.push(format!("controlport={}", self.control_port()));
        initial_caps.push(format!("fileport={file_port}"));
        initial_caps.push(format!("inputport={input_port}"));
        initial_caps.push(tetherly_core::input_units_cap());
        initial_caps.push(tetherly_core::INPUT_UNICODE_CAP.to_string());
        initial_caps.push("screencodecs=zstd,h264".to_string());
        initial_caps.push(tetherly_core::SCREEN_DISPLAYS_CAP.to_string());
        initial_caps.push(format!("screenport={screen_port}"));
        if !self.shared.cfg.loopback_only {
            let my_lan_ips = crate::lan::interface_report()
                .into_iter()
                .filter(|r| r.listen && !r.ip.is_loopback())
                .map(|r| r.ip.to_string())
                .collect::<Vec<_>>()
                .join(",");
            if !my_lan_ips.is_empty() {
                initial_caps.push(format!("lanips={my_lan_ips}"));
            }
        }
        CapsUpdate {
            caps: initial_caps,
            node_name: Some(self.name()),
        }
        .to_frame()
        .ok()
    }

    /// Reconcile concrete TCP listeners when DHCP renews a LAN IP (e.g.
    /// `192.168.1.6 -> 192.168.1.7`) or EasyTier brings up its WinTUN interface
    /// after the daemon already started.
    pub(super) async fn reconcile_listeners(&self) {
        if self.shared.cfg.loopback_only || *self.shared.shutdown.borrow() {
            return;
        }
        let _guard = self.shared.reconcile_listeners_lock.lock().await;
        if *self.shared.shutdown.borrow() {
            return;
        }
        crate::lan::invalidate_interface_cache();
        let lan_ips = crate::lan::lan_ips();
        let overlay_ips = crate::sidecar::overlay_bind_ips(&self.shared.cfg.overlay);

        let aborted_any = {
            let mut bound = self
                .shared
                .bound_listen_addrs
                .lock()
                .expect("bound_listen_addrs");
            let mut handles = self
                .shared
                .bound_listener_handles
                .lock()
                .expect("bound_listener_handles");
            let mut evicted = Vec::new();
            bound.retain(|a| {
                let keep = a.ip().is_loopback()
                    || lan_ips.contains(&a.ip())
                    || overlay_ips.contains(&a.ip());
                if !keep {
                    evicted.push(*a);
                }
                keep
            });
            let mut any = false;
            for addr in evicted {
                if let Some(h) = handles.remove(&addr) {
                    h.abort();
                    any = true;
                }
            }
            let stale_keys: Vec<SocketAddr> = handles
                .keys()
                .filter(|a| !bound.contains(*a))
                .copied()
                .collect();
            for addr in stale_keys {
                if let Some(h) = handles.remove(&addr) {
                    h.abort();
                    any = true;
                }
            }
            any
        };
        if aborted_any {
            tokio::task::yield_now().await;
        }

        let ctl_port = self.control_port();
        let file_port = self.file_port();
        let input_port = self.input_port();
        let screen_port = self.screen_port();

        let missing = |ips: &[std::net::IpAddr], port: u16| -> Vec<SocketAddr> {
            if port == 0 {
                return Vec::new();
            }
            let bound = self
                .shared
                .bound_listen_addrs
                .lock()
                .expect("bound_listen_addrs");
            ips.iter()
                .map(|ip| SocketAddr::new(*ip, port))
                .filter(|a| !bound.contains(a))
                .collect()
        };

        let mut new_lan_bound = false;
        for (port, role) in [
            (ctl_port, "control"),
            (file_port, "file"),
            (input_port, "input"),
            (screen_port, "screen"),
        ] {
            let lan_missing = missing(&lan_ips, port);
            if !lan_missing.is_empty() {
                for l in bind_many_optional(&lan_missing).await {
                    let addr = l.local_addr().ok();
                    if let Some(a) = addr {
                        self.record_bound_listener(a);
                        if !a.ip().is_loopback() && role == "control" {
                            new_lan_bound = true;
                        }
                    }
                    let handle = match role {
                        "control" => node_accept_loop(
                            self.clone_handle(),
                            l,
                            "control",
                            |n, s, a| async move { n.accept_one(s, a).await },
                        ),
                        "file" => node_file_accept_loop(
                            self.clone_handle(),
                            l,
                            "file",
                            |n, s, a| async move { n.accept_file_or_reverse_pull(s, a).await },
                        ),
                        "input" => node_accept_loop(
                            self.clone_handle(),
                            l,
                            "input",
                            |n, s, a| async move { n.accept_input(s, a).await },
                        ),
                        _ => node_accept_loop(
                            self.clone_handle(),
                            l,
                            "screen",
                            |n, s, a| async move { n.accept_screen(s, a).await },
                        ),
                    };
                    self.record_listener_handle(addr, handle);
                }
            }

            let ov_missing = missing(&overlay_ips, port);
            if !ov_missing.is_empty() {
                for l in crate::lan::bind_overlay(&ov_missing).await {
                    let addr = l.local_addr().ok();
                    if let Some(a) = addr {
                        self.record_bound_listener(a);
                    }
                    let handle = match role {
                        "control" => node_accept_loop(
                            self.clone_handle(),
                            l,
                            "overlay control",
                            |n, s, a| async move { n.accept_one(s, a).await },
                        ),
                        "file" => node_file_accept_loop(
                            self.clone_handle(),
                            l,
                            "overlay file",
                            |n, s, a| async move { n.accept_file_or_reverse_pull(s, a).await },
                        ),
                        "input" => node_accept_loop(
                            self.clone_handle(),
                            l,
                            "overlay input",
                            |n, s, a| async move { n.accept_input(s, a).await },
                        ),
                        _ => node_accept_loop(
                            self.clone_handle(),
                            l,
                            "overlay screen",
                            |n, s, a| async move { n.accept_screen(s, a).await },
                        ),
                    };
                    self.record_listener_handle(addr, handle);
                }
            }
        }

        if new_lan_bound {
            info!("new LAN address bound; refreshing mDNS advertisement and peer lanips");
            if self.is_advertise_enabled() {
                self.advertise_mdns();
            }
            if let Some(frame) = self.build_local_caps_frame() {
                for p in self.live_peers() {
                    let _ = self.send_to(&p.device_id, frame.clone()).await;
                }
            }
        }
    }

    pub fn shutdown(&self) {
        self.disarm_input_capture();
        self.shared.airplay.stop();
        crate::platform::restore_system_cursor_if_hidden();
        let _ = self.shared.shutdown.send(true);
        if let Some(tx) = self
            .shared
            .advertise_stop
            .lock()
            .expect("advertise_stop")
            .take()
        {
            let _ = tx.send(true);
        }
        if let Ok(mut sessions) = self.shared.sessions.try_lock() {
            sessions.clear();
        }
        // Wake every file worker before dropping its source ownership; this
        // makes shutdown the same terminal path as user cancellation.
        let cancel_senders = {
            let mut cancels = self.shared.transfer_cancels.lock().expect("cancels");
            cancels.drain().map(|(_, tx)| tx).collect::<Vec<_>>()
        };
        for tx in cancel_senders {
            let _ = tx.send(());
        }
        self.shared.pending_out.lock().expect("pending").clear();
        // Reuse the normal terminal transition so shutdown updates failure
        // statistics, outbox history, and observers exactly like timeout or
        // user cancellation. Collect IDs first because the transition also
        // mutates/prunes the active-transfer map.
        let in_flight = {
            let transfers = self.shared.active_transfers.lock().expect("transfers");
            transfers
                .values()
                .filter(|transfer| {
                    transfer.phase == TransferPhase::Transferring
                        || transfer.phase == TransferPhase::Verifying
                })
                .map(|transfer| transfer.transfer_id.clone())
                .collect::<Vec<_>>()
        };
        for transfer_id in in_flight {
            self.set_transfer_phase(
                &transfer_id,
                TransferPhase::Failed,
                Some("node shutdown".into()),
            );
        }
        self.shared.live.lock().expect("live").clear();
        self.shared
            .ping_waiters
            .lock()
            .expect("ping_waiters")
            .clear();
    }

    pub fn restart_daemon(
        &self,
        replacement_path: Option<&str>,
        delay_ms: Option<u64>,
    ) -> Result<crate::uihttp::DaemonRestartReport, String> {
        // Single-flight gate: two concurrent restarts would interleave the
        // rename/copy sequence and can leave a corrupt or missing daemon
        // binary. The second caller fails fast instead.
        let restart_guard = acquire_restart_guard(&RESTART_IN_PROGRESS)?;
        let report = self.restart_daemon_inner(replacement_path, delay_ms, None)?;
        // Scheduled shutdown will exit this process shortly; keep the gate armed
        // until process termination so no second restart can interleave mid-window.
        restart_guard.commit();
        Ok(report)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn restart_daemon_with_exe(
        &self,
        relaunch_exe: &std::path::Path,
        delay_ms: Option<u64>,
    ) -> Result<crate::uihttp::DaemonRestartReport, String> {
        let restart_guard = acquire_restart_guard(&RESTART_IN_PROGRESS)?;
        let report = self.restart_daemon_inner(None, delay_ms, Some(relaunch_exe))?;
        restart_guard.commit();
        Ok(report)
    }

    fn restart_daemon_inner(
        &self,
        replacement_path: Option<&str>,
        delay_ms: Option<u64>,
        relaunch_override: Option<&std::path::Path>,
    ) -> Result<crate::uihttp::DaemonRestartReport, String> {
        let old_pid = std::process::id();
        let current_exe = match relaunch_override {
            Some(p) => p.to_path_buf(),
            None => std::env::current_exe()
                .map_err(|e| format!("cannot determine current executable path: {e}"))?,
        };

        let replacement_info = if let Some(rep) = replacement_path {
            let canonical = validate_replacement_binary(&self.shared.cfg.data_dir, rep)?;

            // On Windows, running binaries are write-locked, but NTFS allows
            // renaming a running binary. Sequence: stage & fsync `.new.tmp`
            // first, rename the running binary aside, atomically rename the
            // replacement into place, and roll back to the backup on any
            // failure (including preflight or spawn) so a half-updated state
            // can never persist.
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            #[cfg(windows)]
            let old_backup = current_exe.with_extension(format!("exe.old.{timestamp}"));
            #[cfg(not(windows))]
            let old_backup = current_exe.with_extension(format!("old.{timestamp}"));

            let staging_tmp = current_exe.with_extension("new.tmp");
            let _ = std::fs::remove_file(&staging_tmp);
            std::fs::copy(&canonical, &staging_tmp).map_err(|e| {
                let _ = std::fs::remove_file(&staging_tmp);
                format!("failed to stage replacement binary: {e}")
            })?;
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&staging_tmp) {
                let _ = f.sync_all();
                drop(f);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&staging_tmp, std::fs::Permissions::from_mode(0o755));
            }

            if let Err(e) = std::fs::rename(&current_exe, &old_backup) {
                let _ = std::fs::remove_file(&staging_tmp);
                return Err(format!(
                    "failed to rename current running binary to {old_backup:?}: {e}"
                ));
            }

            if let Err(e) = std::fs::rename(&staging_tmp, &current_exe) {
                let _ = std::fs::remove_file(&staging_tmp);
                rollback_binary(&old_backup, &current_exe);
                return Err(format!(
                    "failed to place replacement binary at {current_exe:?}: {e}"
                ));
            }

            // Readiness preflight: run the new binary in a cheap `--help`
            // mode before the old daemon schedules its own exit. A broken
            // build (bad link, missing runtime, corrupt image) fails here
            // while the old daemon is still alive to serve requests.
            if let Err(e) = preflight_new_binary(&current_exe) {
                rollback_binary(&old_backup, &current_exe);
                return Err(format!("replacement binary failed preflight: {e}"));
            }

            Some((canonical.display().to_string(), old_backup))
        } else {
            None
        };

        let supervised = crate::platform::is_supervised_windows();
        let (action, new_pid, message, exit_code) = if supervised {
            let act = match &replacement_info {
                Some((src, _)) => format!("replaced_and_restarting_supervised (from {src})"),
                None => "restarting_supervised".to_string(),
            };
            let code = crate::platform::EXIT_HOT_RESTART;
            (
                act,
                0,
                format!("supervised daemon PID {old_pid} exiting with code {code} for relaunch"),
                code,
            )
        } else {
            let act = match &replacement_info {
                Some((src, _)) => format!("replaced_and_restarted (from {src})"),
                None => "restarted".to_string(),
            };
            let mut cmd = std::process::Command::new(&current_exe);
            cmd.args(std::env::args_os().skip(1));
            cmd.stdin(std::process::Stdio::null());
            // Detach the new daemon from this process's console/job so a parent
            // console close or job teardown cannot take the replacement with it.
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
                const DETACHED_PROCESS: u32 = 0x0000_0008;
                cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                unsafe {
                    cmd.pre_exec(|| {
                        // New session: immune to terminal SIGHUP propagation.
                        let _ = libc::setsid();
                        Ok(())
                    });
                }
            }

            let child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    if let Some((_, ref old_backup)) = replacement_info {
                        rollback_binary(old_backup, &current_exe);
                    }
                    return Err(format!(
                        "failed to spawn new daemon process {:?}: {e}",
                        current_exe
                    ));
                }
            };
            let pid = child.id();
            (
                act,
                pid,
                format!(
                    "daemon spawned successfully with PID {pid}; terminating parent PID {old_pid}"
                ),
                0,
            )
        };

        self.shared
            .requested_exit_code
            .store(exit_code, Ordering::SeqCst);

        let node = self.clone_handle();
        // Clamp the hand-off window: the port bind retry budget on the new
        // daemon is ~1s (20 x 50ms), so a much larger delay would guarantee
        // the new process loses the bind race and dies while this one lives
        // on, reporting a restart that never actually happened.
        let wait_ms = delay_ms.unwrap_or(50).min(1000);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
            node.shutdown();
            // Safety net: if `node.run()` stalls during shutdown, force-exit with
            // the requested code so the supervisor still respawns us.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            std::process::exit(exit_code);
        });

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        Ok(crate::uihttp::DaemonRestartReport {
            ok: true,
            action,
            old_pid,
            new_pid,
            message,
            timestamp_ms: now_ms,
        })
    }

    pub(super) fn attach<'a>(
        &'a self,
        sess: ActiveSession,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let _ = self
                .attach_with_direction(sess, super::SessionDirection::Outbound)
                .await;
        })
    }

    pub(super) fn attach_with_direction<'a>(
        &'a self,
        sess: ActiveSession,
        direction: super::SessionDirection,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        self.attach_with_direction_and_path(sess, direction, None)
    }

    pub(super) fn attach_with_direction_and_path<'a>(
        &'a self,
        mut sess: ActiveSession,
        direction: super::SessionDirection,
        path_override: Option<PathKind>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            let peer_id = sess.peer_id.clone();
            let name = sess.peer_hello.name.clone();
            let platform = sess.peer_hello.platform.clone();
            let now_ms = self.shared.clock.unix_ms();
            self.shared
                .peer_platforms
                .lock()
                .expect("peer_platforms")
                .insert(peer_id.clone(), platform.clone());
            let addr = sess.peer_addr;
            if path_override != Some(PathKind::Relay) {
                if let std::net::IpAddr::V4(v4) = addr.ip() {
                    if tetherly_core::in_overlay(v4, &self.shared.cfg.overlay.cidrs) {
                        self.shared
                            .overlay_peer_cache
                            .lock()
                            .expect("overlay_peer_cache")
                            .insert(v4, super::OverlayPeerScanEntry::KnownPeer(peer_id.clone()));
                    }
                }
            }
            let incoming =
                path_override.unwrap_or_else(|| path_kind(addr, &self.shared.cfg.overlay.cidrs));
            let (tx, mut rx) = mpsc::channel::<InnerFrame>(SESSION_QUEUE_DEPTH);
            let replaced = {
                let mut sessions = self.shared.sessions.lock().await;
                if self.is_blocked(peer_id.as_str()) || !self.is_trusted(&peer_id) {
                    warn!(
                        peer = %peer_id,
                        %addr,
                        "control session attach aborted: peer blocked or untrusted"
                    );
                    return false;
                }
                let carried = {
                    let live = self.shared.live.lock().expect("live");
                    if let Some(cur) = live.get(&peer_id) {
                        if tetherly_core::prefer_existing(cur.path, incoming) == cur.path
                            && cur.path != incoming
                        {
                            debug!(
                                peer = %peer_id,
                                %addr,
                                existing = ?cur.path,
                                ?incoming,
                                "keep higher-priority path; drop attach"
                            );
                            return false;
                        }
                        let channel_alive =
                            sessions.get(&peer_id).is_some_and(|tx| !tx.is_closed());
                        if channel_alive && cur.path == incoming {
                            let meta = self
                                .shared
                                .session_meta
                                .lock()
                                .expect("session_meta")
                                .get(&peer_id)
                                .copied();
                            // Simultaneous-dial glare tie-breaker: when Inbound and
                            // Outbound sessions cross in flight (<2s), the connection
                            // initiated by the lexicographically smaller DeviceId wins
                            // on BOTH peers so neither mutually kills the survivor.
                            if let Some((cur_dir, est_ms)) = meta {
                                if cur_dir != direction && now_ms.saturating_sub(est_ms) < 2_000 {
                                    let my_id = self.shared.identity.device_id();
                                    let incoming_wins = match direction {
                                        super::SessionDirection::Outbound => {
                                            my_id.as_str() < peer_id.as_str()
                                        }
                                        super::SessionDirection::Inbound => {
                                            peer_id.as_str() < my_id.as_str()
                                        }
                                    };
                                    if !incoming_wins {
                                        debug!(
                                            peer = %peer_id,
                                            %addr,
                                            ?direction,
                                            "simultaneous dial glare lost tie-breaker; keeping existing session"
                                        );
                                        return false;
                                    }
                                }
                            }
                        }
                        Some((
                            cur.file_port,
                            cur.input_port,
                            cur.screen_port,
                            cur.caps.clone(),
                            cur.rtt_ms,
                        ))
                    } else {
                        None
                    }
                };
                let (prev_file, prev_input, prev_screen, prev_caps, prev_rtt) =
                    carried.unwrap_or((None, None, None, Vec::new(), None));
                let initial_caps = if prev_caps.is_empty() {
                    sess.peer_hello.caps.clone()
                } else {
                    prev_caps
                };
                self.shared
                    .session_meta
                    .lock()
                    .expect("session_meta")
                    .insert(peer_id.clone(), (direction, now_ms));
                let old = sessions.insert(peer_id.clone(), tx.clone());
                self.shared.live.lock().expect("live").insert(
                    peer_id.clone(),
                    LivePeer {
                        device_id: peer_id.clone(),
                        name: name.clone(),
                        platform: platform.clone(),
                        addr,
                        handshake_hash: *sess.handshake_hash(),
                        file_port: prev_file,
                        input_port: prev_input,
                        screen_port: prev_screen,
                        caps: initial_caps,
                        path: incoming,
                        rtt_ms: prev_rtt,
                        last_seen_ms: now_ms,
                    },
                );
                old
            };
            if let Some(old) = replaced {
                // Close the superseded session after a short grace instead of
                // leaving it alive forever: the peer gets time to attach the
                // replacement first, so the old session's close does not look
                // like the peer going down on its side.
                info!(peer = %peer_id, %addr, "control session superseded; closing previous");
                tokio::spawn(async move {
                    tokio::time::sleep(SUPERSEDED_SESSION_GRACE).await;
                    drop(old);
                });
            }
            self.emit(peer_up(&peer_id, &name, &platform));
            match incoming {
                PathKind::Lan => info!(peer = %peer_id, %addr, "path lan"),
                PathKind::Overlay => info!(peer = %peer_id, %addr, "path overlay"),
                PathKind::Relay => info!(peer = %peer_id, %addr, "path relay"),
            }
            if let Some(frame) = self.build_local_caps_frame() {
                let _ = tx.try_send(frame);
            }
            if let Some(frame) = self.shelf_catalog_frame(&peer_id) {
                let _ = tx.try_send(frame);
            }
            if let Some(frame) = self.initial_topology_frame_for_peer(&peer_id) {
                let _ = tx.try_send(frame);
            }
            let node = self.clone_handle();
            let clock = self.shared.clock.clone();
            let mut stop = self.shared.shutdown.subscribe();
            let wake_grace_until_mono = Arc::new(AtomicU64::new(0));
            self.spawn_session_keepalive_with_grace(
                &peer_id,
                &tx,
                Some(wake_grace_until_mono.clone()),
            );
            let my_tx = tx.downgrade();
            self.shared.telemetry.record_session_established();
            let peer_id_io = peer_id.clone();
            tokio::spawn(async move {
                let peer_id = peer_id_io;
                const POST_WAKE_GRACE_MS: u64 = 15_000;
                let hb = node.shared.heartbeat_config.lock().expect("hb").clone();
                let mut live = Liveness::with(
                    std::time::Duration::from_secs(hb.interval_secs.max(1)),
                    std::time::Duration::from_secs(hb.deadline_secs.max(hb.interval_secs)),
                    clock.monotonic_ms(),
                );
                let mut last_tick_mono_ms = clock.monotonic_ms();
                let mut last_tick_wall_ms = clock.unix_ms();
                loop {
                    let (interval_secs, current_deadline) = {
                        let cfg = node.shared.heartbeat_config.lock().expect("hb");
                        (cfg.interval_secs.max(1), cfg.deadline_secs.max(1))
                    };
                    if live.deadline().as_secs() != current_deadline {
                        live.set_deadline(std::time::Duration::from_secs(current_deadline));
                    }
                    tokio::select! {
                        _ = stop.changed() => {
                            if *stop.borrow() {
                                break;
                            }
                        }
                        outbound = rx.recv() => {
                            match outbound {
                                Some(frame) => {
                                    let now_mono = clock.monotonic_ms();
                                    let now_wall = clock.unix_ms();
                                    let wake_threshold = interval_secs.saturating_mul(1000).saturating_add(10_000);
                                    if now_mono.saturating_sub(last_tick_mono_ms) > wake_threshold
                                        || now_wall.saturating_sub(last_tick_wall_ms) > wake_threshold
                                    {
                                        let grace_ms = interval_secs.saturating_mul(1000).max(POST_WAKE_GRACE_MS);
                                        let new_grace = now_mono.saturating_add(grace_ms);
                                        wake_grace_until_mono.fetch_max(new_grace, Ordering::AcqRel);
                                    }
                                    last_tick_mono_ms = now_mono;
                                    last_tick_wall_ms = now_wall;

                                    let grace_until = wake_grace_until_mono.load(Ordering::Acquire);
                                    if now_mono >= grace_until && live.is_expired(now_mono) {
                                        warn!(peer = %peer_id, "session liveness lost");
                                        break;
                                    }
                                    let frame_len = (frame.payload.len() + 12) as u64;
                                    let frame_ty = frame.ty;
                                    if let Err(e) = sess.send_bounded(frame).await {
                                        warn!(%e, "send");
                                        break;
                                    }
                                    node.shared.telemetry.record_control_tx(frame_len, frame_ty);
                                }
                                None => break,
                            }
                        }
                        inbound = sess.recv_event() => {
                            match inbound {
                                Ok(ev) => {
                                    let now_mono = clock.monotonic_ms();
                                    let now_wall = clock.unix_ms();
                                    last_tick_mono_ms = now_mono;
                                    last_tick_wall_ms = now_wall;
                                    live.on_inbound(now_mono);
                                    {
                                        let mut live_map = node.shared.live.lock().expect("live");
                                        if let Some(p) = live_map.get_mut(&peer_id) {
                                            p.last_seen_ms = now_wall;
                                        }
                                    }
                                    if let Err(e) = node.handle_event(&peer_id, ev, &mut sess).await {
                                        warn!(%e, "event");
                                        break;
                                    }
                                }
                                Err(e) => {
                                    debug!(%e, "recv end");
                                    break;
                                }
                            }
                        }
                    }
                }
                node.shared.telemetry.record_session_closed();
                let still_mine = node.release_session(&peer_id, &my_tx).await;
                if still_mine {
                    node.shared.reconnect_wake.notify_one();
                    node.shared
                        .ping_waiters
                        .lock()
                        .expect("ping_waiters")
                        .remove(&peer_id);
                    node.abort_input_client_for_peer(&peer_id);
                    // Evict any outbound 45719 channel bound to the downed peer
                    // so `server_pump` wakes into its 2.5s reconnect grace window
                    // instead of hanging on a half-open TCP socket.
                    let evicted_tx = {
                        let mut out = node.shared.input_out.lock().expect("input_out");
                        let mut evicted = node
                            .shared
                            .input_peer_down_evicted_gen
                            .lock()
                            .expect("input_peer_down_evicted_gen");
                        let mut out_ip = node.shared.input_out_ip.lock().expect("input_out_ip");
                        let mut out_peer =
                            node.shared.input_out_peer.lock().expect("input_out_peer");
                        if out_peer.as_ref() == Some(&peer_id) {
                            *out_ip = None;
                            *out_peer = None;
                            out.take().map(|(gen, tx)| {
                                *evicted = Some(gen);
                                tx
                            })
                        } else {
                            None
                        }
                    };
                    drop(evicted_tx);
                    let target_held_tunnel = node
                        .shared
                        .active_input_tunnel
                        .lock()
                        .expect("active_input_tunnel")
                        .as_ref()
                        .is_some_and(|s| {
                            s.role == tetherly_core::InputTunnelRole::Target
                                && s.peer_id == peer_id.as_str()
                        });
                    if target_held_tunnel {
                        node.release_input_tunnel_local("peer disconnected");
                        {
                            let mut ip = node.shared.input_peer.lock().expect("input_peer");
                            if ip.as_ref() == Some(&peer_id) {
                                *ip = None;
                            }
                        }
                        *node.shared.input_seat.lock().expect("seat") = Some(CursorSeat::Local);
                        node.reset_reverse_arming_state();
                        node.emit(UiEvent::input_seat_changed("local", false, None));
                    }
                    node.shared
                        .peer_topologies
                        .lock()
                        .expect("peer_topologies")
                        .remove(peer_id.as_str());
                    node.shared
                        .topology_last_seen_rev
                        .lock()
                        .expect("topology_last_seen_rev")
                        .remove(peer_id.as_str());
                    node.clear_input_seat_if_owned_by(&peer_id);
                    node.teardown_remote_session_for_peer(&peer_id, "peer down")
                        .await;
                    node.shared
                        .pending_out
                        .lock()
                        .expect("pending")
                        .retain(|_, outbound| outbound.peer != peer_id);
                    // Drag reverse path: a peer going down must not leave
                    // pending drop registrations or an in-flight target
                    // session behind — a stale registration would mis-claim
                    // an arbitrary later FileOffer from the (re)connected
                    // peer and apply MOTW + reveal to a normal transfer.
                    {
                        let mut pending = node
                            .shared
                            .pending_drag_drops
                            .lock()
                            .expect("pending_drag_drops");
                        let stale_ids: Vec<u64> = pending
                            .iter()
                            .filter(|(_, p)| p.peer == peer_id)
                            .map(|(id, _)| *id)
                            .collect();
                        for id in &stale_ids {
                            pending.remove(id);
                        }
                        let active_drag_id = node
                            .shared
                            .drag_target
                            .lock()
                            .expect("drag_target")
                            .active_session()
                            .map(|s| s.drag_id);
                        if active_drag_id.is_some_and(|id| stale_ids.contains(&id)) {
                            node.shared.drag_target.lock().expect("drag_target").reset();
                        }
                    }
                    node.shelf_peer_down(&peer_id);
                    node.emit(UiEvent::PeerDown {
                        device_id: peer_id.to_string(),
                    });
                }
            });
            // Persist `peer_names.json` (which fsyncs) off the async worker
            // after the session I/O loop is already running so outbound frames
            // queued by callers immediately after `live` becomes visible are
            // pumped without disk I/O delay.
            let node_for_name = self.clone_handle();
            let _ = tokio::task::spawn_blocking(move || {
                node_for_name.remember_peer_name(&peer_id, &name);
            })
            .await;
            true
        })
    }

    /// Install a freshly attached control session as the peer's current one
    /// (test helper; production paths hold the lock inline in `attach_with_direction`).
    #[cfg(test)]
    pub(super) async fn register_session(
        &self,
        peer: LivePeer,
        tx: mpsc::Sender<InnerFrame>,
    ) -> Option<mpsc::Sender<InnerFrame>> {
        let mut sessions = self.shared.sessions.lock().await;
        let old = sessions.insert(peer.device_id.clone(), tx);
        self.shared
            .live
            .lock()
            .expect("live")
            .insert(peer.device_id.clone(), peer);
        drop(sessions);
        old
    }

    /// Clear `input_seat` only when `peer` owns the active roaming seat,
    /// never clobbering an unrelated peer's seat.
    ///
    /// Leaves `input_peer` intact so the input channel pump
    /// (`server_pump.rs`) still passes its `still_current` ownership guard,
    /// runs the 2.5s reconnect grace window / rescues `input_engine` back to
    /// `Local`, and clears `input_peer` itself.
    pub(super) fn clear_input_seat_if_owned_by(&self, peer: &DeviceId) {
        let owns_seat = {
            let ip = self.shared.input_peer.lock().expect("input_peer");
            let active_tun = self
                .shared
                .active_input_tunnel
                .lock()
                .expect("active_input_tunnel");
            ip.as_ref() == Some(peer)
                || active_tun
                    .as_ref()
                    .is_some_and(|s| s.peer_id == peer.as_str())
        };
        if owns_seat {
            *self.shared.input_seat.lock().expect("seat") = None;
        }
    }

    /// Drop the peer's registration if it still belongs to the exiting
    /// session. Returns whether it did (and so whether PeerDown is due).
    pub(super) async fn release_session(
        &self,
        peer: &DeviceId,
        mine: &mpsc::WeakSender<InnerFrame>,
    ) -> bool {
        // Ownership is channel identity, not peer address: a re-dial through
        // the same NAT mapping reuses the address. Checked and released under
        // the `sessions` lock, which `attach_with_direction` also holds while
        // it writes both maps, so the two maps always change together.
        let mut sessions = self.shared.sessions.lock().await;
        let still_mine = match (mine.upgrade(), sessions.get(peer)) {
            (Some(me), Some(cur)) => me.same_channel(cur),
            _ => false,
        };
        if still_mine {
            sessions.remove(peer);
            self.shared.live.lock().expect("live").remove(peer);
            self.native_drag_peer_down(peer);
        }
        still_mine
    }

    /// Keepalive: a ping every heartbeat keeps the NAT mapping warm and, more
    /// importantly, gives the peer something to answer, so `Liveness` can tell
    /// a merely-quiet session from a dead one.
    ///
    /// Holds only a weak sender: the registration in `sessions` is the one
    /// strong owner, so removing or replacing it (forget, block, reconnect)
    /// closes the channel and ends the session task. A strong clone here kept
    /// every superseded session alive as a pinging zombie.
    #[cfg(test)]
    pub(super) fn spawn_session_keepalive(&self, peer: &DeviceId, tx: &mpsc::Sender<InnerFrame>) {
        self.spawn_session_keepalive_with_grace(peer, tx, None);
    }

    fn spawn_session_keepalive_with_grace(
        &self,
        peer: &DeviceId,
        tx: &mpsc::Sender<InnerFrame>,
        wake_grace_until_mono: Option<Arc<AtomicU64>>,
    ) {
        let keep_tx = tx.downgrade();
        let keep_clock = self.shared.clock.clone();
        let mut keep_stop = self.shared.shutdown.subscribe();
        let keep_node = self.clone_handle();
        let keep_peer = peer.clone();
        tokio::spawn(async move {
            const POST_WAKE_GRACE_MS: u64 = 15_000;
            let mut last_mono_ms = keep_clock.monotonic_ms();
            let mut last_wall_ms = keep_clock.unix_ms();
            loop {
                let interval_secs = keep_node
                    .shared
                    .heartbeat_config
                    .lock()
                    .expect("heartbeat")
                    .interval_secs
                    .max(1);
                tokio::select! {
                    _ = keep_stop.changed() => {
                        if *keep_stop.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_secs(interval_secs)) => {
                        let now_mono_ms = keep_clock.monotonic_ms();
                        let now_ms = keep_clock.unix_ms();
                        let elapsed_mono_ms = now_mono_ms.saturating_sub(last_mono_ms);
                        let elapsed_wall_ms = now_ms.saturating_sub(last_wall_ms);
                        last_mono_ms = now_mono_ms;
                        last_wall_ms = now_ms;
                        let wake_threshold_ms = interval_secs.saturating_mul(1000).saturating_add(10_000);
                        if elapsed_mono_ms > wake_threshold_ms || elapsed_wall_ms > wake_threshold_ms {
                            tracing::info!(
                                elapsed_mono_ms,
                                elapsed_wall_ms,
                                interval_secs,
                                "clock jump detected (system wake); granting grace, reconciling listeners and waking reconnect"
                            );
                            if let Some(ref grace) = wake_grace_until_mono {
                                let grace_ms = interval_secs.saturating_mul(1000).max(POST_WAKE_GRACE_MS);
                                grace.fetch_max(now_mono_ms.saturating_add(grace_ms), Ordering::AcqRel);
                            }
                            keep_node.reconcile_listeners().await;
                            keep_node.shared.reconnect_wake.notify_one();
                        }
                        let Some(tx) = keep_tx.upgrade() else {
                            break;
                        };
                        match tx.try_send(ping(now_ms)) {
                            Ok(()) => {
                                let mut trackers =
                                    keep_node.shared.link_trackers.lock().expect("link_trackers");
                                trackers
                                    .entry(keep_peer.clone())
                                    .or_insert_with(|| PeerLinkTracker::new(now_ms))
                                    .record_ping_sent(now_ms);
                            }
                            // A full queue is backpressure, not a dead peer.
                            Err(mpsc::error::TrySendError::Full(_)) => {}
                            Err(mpsc::error::TrySendError::Closed(_)) => break,
                        }
                    }
                }
            }
        });
    }

    pub(super) async fn handle_event(
        &self,
        peer: &DeviceId,
        ev: SessionEvent,
        sess: &mut ActiveSession,
    ) -> Result<(), tetherly_net::NetError> {
        let (ev_bytes, ev_ty) = match &ev {
            SessionEvent::Ping(_) => (20u64, tetherly_core::frame::TYPE_PING),
            SessionEvent::Pong(_) => (20u64, tetherly_core::frame::TYPE_PONG),
            SessionEvent::Notify(p) => (
                (p.app_id.len() + p.title.len() + p.body.len() + 32) as u64,
                tetherly_core::frame::TYPE_NOTIFY_PUSH,
            ),
            SessionEvent::Dismiss(_) => (24u64, tetherly_core::frame::TYPE_NOTIFY_DISMISS),
            SessionEvent::Reply(r) => (
                (r.app_id.len() + r.text.len() + 32) as u64,
                tetherly_core::frame::TYPE_NOTIFY_REPLY,
            ),
            SessionEvent::Clip(c) => (
                (c.text.as_ref().map_or(0, |s| s.len()) + 32) as u64,
                tetherly_core::frame::TYPE_CLIP_SET,
            ),
            SessionEvent::TextMessage(m) => (
                (m.text.len() + 32) as u64,
                tetherly_core::frame::TYPE_TEXT_MESSAGE,
            ),
            SessionEvent::ResourceHandoff(h) => (
                (h.url.len() + h.title.len() + 32) as u64,
                tetherly_core::frame::TYPE_RESOURCE_HANDOFF,
            ),
            SessionEvent::MediaCommand(c) => (
                (c.id.len() + 32) as u64,
                tetherly_core::frame::TYPE_MEDIA_COMMAND,
            ),
            SessionEvent::MediaState(s) => (
                (s.title.len() + s.artist.len() + s.album.len() + 48) as u64,
                tetherly_core::frame::TYPE_MEDIA_STATE,
            ),
            SessionEvent::BatteryState(_) => (48u64, tetherly_core::frame::TYPE_BATTERY_STATE),
            SessionEvent::LocateRequest(r) => (
                (r.request_id.len() + r.message.as_ref().map(|m| m.len()).unwrap_or(0) + 48) as u64,
                tetherly_core::frame::TYPE_LOCATE_REQUEST,
            ),
            SessionEvent::LocateStop(s) => (
                (s.request_id.as_ref().map(|r| r.len()).unwrap_or(0) + s.reason.len() + 32) as u64,
                tetherly_core::frame::TYPE_LOCATE_STOP,
            ),
            SessionEvent::FileOffer(f) => (
                (f.transfer_id.len()
                    + f.files.iter().map(|item| item.name.len()).sum::<usize>()
                    + 64) as u64,
                tetherly_core::frame::TYPE_FILE_OFFER,
            ),
            SessionEvent::FileAccept(_) => (32u64, tetherly_core::frame::TYPE_FILE_ACCEPT),
            SessionEvent::FileReject(_) => (32u64, tetherly_core::frame::TYPE_FILE_REJECT),
            SessionEvent::FileDone(_) => (32u64, tetherly_core::frame::TYPE_FILE_DONE),
            SessionEvent::DragControl(_) => (64u64, tetherly_core::frame::TYPE_DRAG_CONTROL),
            SessionEvent::Shelf(_) => (256u64, tetherly_core::frame::TYPE_SHELF),
            SessionEvent::Caps(_) => (32u64, tetherly_core::frame::TYPE_CAPS_UPDATE),
            SessionEvent::ActionListReq(r) => (
                (r.request_id.len() + 32) as u64,
                tetherly_core::frame::TYPE_ACTION_LIST_REQ,
            ),
            SessionEvent::ActionListResp(r) => (
                (r.request_id.len() + r.actions.len() * 64 + 32) as u64,
                tetherly_core::frame::TYPE_ACTION_LIST_RESP,
            ),
            SessionEvent::ActionTrigger(t) => (
                (t.trigger_id.len() + t.action_id.len() + 32) as u64,
                tetherly_core::frame::TYPE_ACTION_TRIGGER,
            ),
            SessionEvent::ActionResult(res) => (
                (res.trigger_id.len()
                    + res.action_id.len()
                    + res.output_summary.as_ref().map(|s| s.len()).unwrap_or(0)
                    + res.error_message.as_ref().map(|s| s.len()).unwrap_or(0)
                    + 48) as u64,
                tetherly_core::frame::TYPE_ACTION_RESULT,
            ),
            SessionEvent::FocusState(st) => (
                (st.reason.as_ref().map(|s| s.len()).unwrap_or(0) + 32) as u64,
                tetherly_core::frame::TYPE_FOCUS_STATE,
            ),
            SessionEvent::FocusSyncReq(req) => (
                (req.request_id.len() + 32) as u64,
                tetherly_core::frame::TYPE_FOCUS_SYNC_REQ,
            ),
            SessionEvent::TopologyState(st) => (
                (st.device_id.len() + st.neighbors.len() * 48 + 64) as u64,
                tetherly_core::frame::TYPE_TOPOLOGY_STATE,
            ),
            SessionEvent::TopologySyncReq(req) => (
                (req.request_id.len() + 32) as u64,
                tetherly_core::frame::TYPE_TOPOLOGY_SYNC_REQ,
            ),
            SessionEvent::InputTunnelRequest(req) => (
                (req.session_id.len() + req.client_device_id.len() + 48) as u64,
                tetherly_core::frame::TYPE_INPUT_TUNNEL_REQUEST,
            ),
            SessionEvent::InputTunnelResp(resp) => (
                (resp.session_id.len() + resp.reject_reason.as_ref().map_or(0, |s| s.len()) + 48)
                    as u64,
                tetherly_core::frame::TYPE_INPUT_TUNNEL_RESP,
            ),
            SessionEvent::InputTunnelRelease(rel) => (
                (rel.session_id.len() + rel.reason.len() + 48) as u64,
                tetherly_core::frame::TYPE_INPUT_TUNNEL_RELEASE,
            ),
            SessionEvent::InputTunnelHeartbeat(hb) => (
                (hb.session_id.len() + 32) as u64,
                tetherly_core::frame::TYPE_INPUT_TUNNEL_HEARTBEAT,
            ),
            SessionEvent::RemoteSessionRequest(req) => (
                (req.session_id.len() + req.client_device_id.len() + 48) as u64,
                tetherly_core::frame::TYPE_REMOTE_SESSION_REQUEST,
            ),
            SessionEvent::RemoteSessionResp(resp) => (
                (resp.session_id.len() + resp.reject_reason.as_ref().map_or(0, |s| s.len()) + 64)
                    as u64,
                tetherly_core::frame::TYPE_REMOTE_SESSION_RESP,
            ),
            SessionEvent::RemoteSessionClose(close) => (
                (close.session_id.len() + close.reason.len() + 48) as u64,
                tetherly_core::frame::TYPE_REMOTE_SESSION_CLOSE,
            ),
            SessionEvent::VirtualDisplayAnnounce(ann) => (
                (ann.display_name.len() + 64) as u64,
                tetherly_core::frame::TYPE_VIRTUAL_DISPLAY_ANNOUNCE,
            ),
            SessionEvent::VirtualDisplayAttach(att) => (
                (att.session_id.len() + att.peer_id.len() + 64) as u64,
                tetherly_core::frame::TYPE_VIRTUAL_DISPLAY_ATTACH,
            ),
            SessionEvent::VirtualDisplayDetach(det) => (
                (det.session_id.len() + det.reason.as_ref().map_or(0, |r| r.len()) + 48) as u64,
                tetherly_core::frame::TYPE_VIRTUAL_DISPLAY_DETACH,
            ),
            SessionEvent::VirtualDisplayFrameAck(ack) => (
                (ack.session_id.len() + 32) as u64,
                tetherly_core::frame::TYPE_VIRTUAL_DISPLAY_FRAME_ACK,
            ),
            SessionEvent::AudioRoutingAnnounce(ann) => (
                (ann.device_name.len() + 64) as u64,
                tetherly_core::frame::TYPE_AUDIO_ROUTING_ANNOUNCE,
            ),
            SessionEvent::AudioRoutingAttach(att) => (
                (att.session_id.len() + att.source_id.len() + 64) as u64,
                tetherly_core::frame::TYPE_AUDIO_ROUTING_ATTACH,
            ),
            SessionEvent::AudioRoutingDetach(det) => (
                (det.session_id.len() + det.reason.as_ref().map_or(0, |r| r.len()) + 48) as u64,
                tetherly_core::frame::TYPE_AUDIO_ROUTING_DETACH,
            ),
            SessionEvent::AudioRoutingChunk(chunk) => (
                (chunk.payload_bytes.len() + 32) as u64,
                tetherly_core::frame::TYPE_AUDIO_ROUTING_CHUNK,
            ),
            SessionEvent::CameraAnnounce(ann) => (
                (ann.device_name.len() + 64) as u64,
                tetherly_core::frame::TYPE_CAMERA_ANNOUNCE,
            ),
            SessionEvent::CameraAttach(att) => (
                (att.session_id.len() + att.peer_id.len() + 64) as u64,
                tetherly_core::frame::TYPE_CAMERA_ATTACH,
            ),
            SessionEvent::CameraDetach(det) => (
                (det.session_id.len() + det.reason.as_ref().map_or(0, |r| r.len()) + 48) as u64,
                tetherly_core::frame::TYPE_CAMERA_DETACH,
            ),
            SessionEvent::CameraFrameChunk(chunk) => (
                (chunk.data.len() + 32) as u64,
                tetherly_core::frame::TYPE_CAMERA_FRAME_CHUNK,
            ),
            SessionEvent::MicAnnounce(ann) => (
                (ann.device_name.len() + 64) as u64,
                tetherly_core::frame::TYPE_MIC_ANNOUNCE,
            ),
            SessionEvent::MicAttach(att) => (
                (att.session_id.len() + att.peer_id.len() + 64) as u64,
                tetherly_core::frame::TYPE_MIC_ATTACH,
            ),
            SessionEvent::MicDetach(det) => (
                (det.session_id.len() + det.reason.as_ref().map_or(0, |r| r.len()) + 48) as u64,
                tetherly_core::frame::TYPE_MIC_DETACH,
            ),
            SessionEvent::MicAudioChunk(chunk) => (
                (chunk.data.len() + 32) as u64,
                tetherly_core::frame::TYPE_MIC_AUDIO_CHUNK,
            ),
            SessionEvent::BenchRequest(req) => (
                (req.session_id.len() + req.peer_id.len() + 48) as u64,
                tetherly_core::frame::TYPE_BENCH_REQUEST,
            ),
            SessionEvent::BenchAccept(acc) => (
                (acc.session_id.len() + 48) as u64,
                tetherly_core::frame::TYPE_BENCH_ACCEPT,
            ),
            SessionEvent::BenchData(data) => (
                (data.data.len() + 32) as u64,
                tetherly_core::frame::TYPE_BENCH_DATA,
            ),
            SessionEvent::BenchReport(rep) => (
                (rep.session_id.len() + 96) as u64,
                tetherly_core::frame::TYPE_BENCH_REPORT,
            ),
            SessionEvent::Unknown(ty) => (32u64, *ty),
        };
        self.shared.telemetry.record_control_rx(ev_bytes, ev_ty);
        match ev {
            SessionEvent::Ping(ts) => {
                let p = pong(ts);
                let p_len = (p.payload.len() + 12) as u64;
                sess.send_bounded(p).await?;
                self.shared
                    .telemetry
                    .record_control_tx(p_len, tetherly_core::frame::TYPE_PONG);
            }
            SessionEvent::Pong(ts) => {
                let now_ms = self.shared.clock.unix_ms();
                let rtt = now_ms.saturating_sub(ts);
                {
                    let mut live = self.shared.live.lock().expect("live");
                    if let Some(p) = live.get_mut(peer) {
                        p.rtt_ms = Some(rtt);
                        p.last_seen_ms = now_ms;
                    }
                }
                self.emit(UiEvent::PeerLatency {
                    device_id: peer.to_string(),
                    rtt_ms: rtt,
                });
                let quality_event = {
                    let mut trackers = self.shared.link_trackers.lock().expect("link_trackers");
                    let tracker = trackers
                        .entry(peer.clone())
                        .or_insert_with(|| PeerLinkTracker::new(now_ms));
                    tracker.record_pong_recv(rtt);
                    let min_rtt_ms = tracker.min_rtt();
                    let max_rtt_ms = tracker.max_rtt();
                    let avg_rtt_ms = tracker.avg_rtt();
                    let jitter_ms = tracker.jitter_ms();
                    let packet_loss_rate = tracker.packet_loss_rate();
                    let grade = tracker.evaluate_grade(true);
                    UiEvent::PeerLinkQualityRefreshed {
                        device_id: peer.to_string(),
                        rtt_ms: rtt,
                        min_rtt_ms,
                        max_rtt_ms,
                        avg_rtt_ms,
                        jitter_ms,
                        packet_loss_rate,
                        grade: format!("{:?}", grade).to_lowercase(),
                        timestamp_ms: now_ms,
                    }
                };
                self.emit(quality_event);
                let waiters = {
                    let mut pw = self.shared.ping_waiters.lock().expect("ping_waiters");
                    pw.remove(peer)
                };
                if let Some(senders) = waiters {
                    for tx in senders {
                        let _ = tx.send(rtt);
                    }
                }
            }
            SessionEvent::Notify(push) => {
                let _ = self.ingest_local_push(peer.clone(), push).await;
            }
            SessionEvent::Dismiss(d) => {
                let dismissed = {
                    let mut hubs = self.shared.hubs.lock().expect("hubs");
                    hubs.notify.dismiss_wire_candidates(peer, &d)
                };
                for c in dismissed {
                    self.emit(UiEvent::CandidateDismissed {
                        id: c.id,
                        source: c.source.to_string(),
                        app_id: c.app_id,
                        uid: c.uid,
                    });
                }
            }
            SessionEvent::Reply(reply) => {
                let text_len = reply.text.len();
                let accepted = {
                    let mut hubs = self.shared.hubs.lock().expect("hubs");
                    hubs.notify.ingest_reply(peer, reply.clone())
                };
                if accepted {
                    // Never log the text; only its length and identity.
                    info!(
                        source = %peer,
                        app_id = %reply.app_id,
                        uid = %reply.uid,
                        text_len,
                        "notify reply queued"
                    );
                    self.emit(UiEvent::ReplyReceived {
                        reply: crate::events::ReplyViewDto::from(ReplyView {
                            id: tetherly_core::notify::reply_id(peer, &reply.app_id, &reply.uid),
                            source: peer.clone(),
                            app_id: reply.app_id.clone(),
                            uid: reply.uid.clone(),
                        }),
                    });
                }
            }
            SessionEvent::Clip(clip) => {
                if let Err(e) = self.apply_clip(peer, clip).await {
                    warn!(%peer, %e, "inbound clipboard apply failed; keeping control session alive");
                }
            }
            SessionEvent::TextMessage(msg) => {
                self.receive_message(peer.as_str(), msg);
            }
            // A re-offer reopens a stale accepted transfer (same bytes, same
            // content-addressed id). While a receive loop for that id is still
            // running it is a duplicate frame, not a new attempt: leave it be.
            SessionEvent::FileOffer(offer)
                if self
                    .shared
                    .transfer_cancels
                    .lock()
                    .expect("cancels")
                    .contains_key(&offer.transfer_id) =>
            {
                info!(
                    transfer = %offer.transfer_id,
                    "duplicate offer while its data is still arriving; ignored"
                );
            }
            SessionEvent::FileOffer(offer) => {
                let total: u64 = offer.files.iter().map(|f| f.size).sum();
                let tid = offer.transfer_id.clone();
                let peer_requires_file_key = sess
                    .peer_hello
                    .caps
                    .iter()
                    .any(|c| c == tetherly_core::FILE_KEY_CAP)
                    || self.peer_has_cap(peer, tetherly_core::FILE_KEY_CAP);
                match offer.decode_file_key() {
                    Err(e) => {
                        warn!(%e, transfer = %tid, peer = %peer, "refused file offer with invalid file_key");
                        let decision = tetherly_core::FileDecision {
                            transfer_id: tid,
                            resume_from: None,
                            reverse_pull: false,
                        };
                        if let Ok(frame) = decision.reject_frame() {
                            let _ = sess.send_bounded(frame).await;
                        }
                        return Ok(());
                    }
                    Ok(None) if peer_requires_file_key => {
                        warn!(
                            transfer = %tid,
                            peer = %peer,
                            "refused file offer missing file_key from filekey=1 peer"
                        );
                        let decision = tetherly_core::FileDecision {
                            transfer_id: tid,
                            resume_from: None,
                            reverse_pull: false,
                        };
                        if let Ok(frame) = decision.reject_frame() {
                            let _ = sess.send_bounded(frame).await;
                        }
                        return Ok(());
                    }
                    Ok(_) => {}
                }
                let hint = {
                    let hubs = self.shared.hubs.lock().expect("hubs");
                    hubs.resume.claim(peer, &tid, total)
                };
                if let Some(off) = hint {
                    info!(transfer = %tid, offset = off, "resuming interrupted transfer");
                }
                // A refused offer (unsafe name, bad digest, over `FILE_MAX`, or a
                // full candidate table) is a peer-side protocol fault, not a
                // session fault: log and drop this one offer, keep the session.
                let offered = {
                    let mut hubs = self.shared.hubs.lock().expect("hubs");
                    hubs.files.offer_resumable(
                        peer.clone(),
                        offer,
                        self.shared.clock.unix_ms(),
                        hint,
                    )
                };
                match offered {
                    Ok(t) => {
                        // Claim a pending drag drop: if this inbound offer is the
                        // first file of a drag-originated drop, bind its
                        // transfer_id to the drag_id so the completion hook can
                        // settle MOTW + reveal.
                        let drag_claimed = self.claim_drag_offer(peer, &tid);
                        if drag_claimed {
                            if let Some(f) = t.files.first() {
                                // A bundled folder is published as the folder.
                                let is_dir = matches!(
                                    f.bundle.as_deref(),
                                    Some(tetherly_core::BUNDLE_DIR_TAR)
                                );
                                let name = if is_dir {
                                    super::bundle::folder_name(&f.name)
                                } else {
                                    f.name.clone()
                                };
                                self.native_drag_bind_typed(&tid, &name, is_dir);
                            }
                        }
                        // v0.2.89: a shelf fetch this node asked for is
                        // expected too — both are user-initiated pulls, so a
                        // trusted sender's offer is accepted without a prompt.
                        let expected = drag_claimed || self.claim_expected_offer(peer, &t);
                        self.emit(file_offered(&t));
                        let is_auto_accept = if expected && self.is_trusted(peer) {
                            true
                        } else {
                            let policy = self
                                .shared
                                .auto_accept_policy
                                .lock()
                                .expect("auto_accept_policy");
                            if policy.enabled && self.is_trusted(peer) {
                                let profile = self.peer_profile(peer);
                                policy.is_eligible(&profile, total)
                            } else {
                                false
                            }
                        };
                        if is_auto_accept {
                            if let Err(e) = self.user_accept_file(&tid).await {
                                warn!(%e, transfer = %tid, "auto-accept failed");
                            } else {
                                self.shared
                                    .auto_accepted_count
                                    .fetch_add(1, Ordering::Relaxed);
                                info!(
                                    transfer = %tid,
                                    "auto-accepted file from trusted peer based on policy"
                                );
                            }
                        }
                    }
                    Err(e) => warn!(%e, transfer = %tid, "refused file offer"),
                }
            }
            SessionEvent::FileAccept(d) => {
                debug!(
                    transfer = %d.transfer_id,
                    resume = ?d.resume_from,
                    reverse_pull = d.reverse_pull,
                    "peer accepted"
                );
                self.on_peer_accepted_file(&d).await;
            }
            SessionEvent::FileReject(d) => {
                info!(transfer = %d.transfer_id, "peer rejected file");
                // Drop the buffered outbound bytes: without this the rejected
                // file's whole body stays in `pending_out` for the node's life.
                self.shared
                    .pending_out
                    .lock()
                    .expect("pending")
                    .remove(&d.transfer_id);
                let cancel_tx = self
                    .shared
                    .transfer_cancels
                    .lock()
                    .expect("cancels")
                    .remove(&d.transfer_id);
                if let Some(tx) = cancel_tx {
                    let _ = tx.send(());
                }
                {
                    let mut hubs = self.shared.hubs.lock().expect("hubs");
                    hubs.files.forget(&d.transfer_id);
                }
                self.set_transfer_phase(
                    &d.transfer_id,
                    TransferPhase::Failed,
                    Some("rejected by peer".into()),
                );
                self.emit(UiEvent::FileRejected {
                    transfer_id: d.transfer_id.clone(),
                    source: peer.to_string(),
                    reason: Some("rejected by peer".into()),
                });
            }
            SessionEvent::FileDone(done) => {
                let mut hubs = self.shared.hubs.lock().expect("hubs");
                match hubs.files.mark_done(&done) {
                    Ok(_) => {
                        self.set_transfer_phase(&done.transfer_id, TransferPhase::Completed, None);
                        self.emit(UiEvent::FileDone {
                            transfer_id: done.transfer_id,
                        });
                    }
                    Err(e) => warn!(%e, "file done"),
                }
            }
            SessionEvent::Caps(update) => {
                let file_port = parse_file_port(&update.caps);
                let input_port = parse_input_port(&update.caps);
                let screen_port = parse_screen_port(&update.caps);
                let adv_ctrl_port = parse_port_cap(&update.caps, "controlport=");
                let features = extract_features(&update.caps);
                if let Some(ref new_name) = update.node_name {
                    self.remember_peer_name(peer, new_name);
                }
                {
                    if let Some(live) = self.shared.live.lock().expect("live").get_mut(peer) {
                        if let Some(port) = file_port {
                            live.file_port = Some(port);
                        }
                        if let Some(port) = input_port {
                            live.input_port = Some(port);
                        }
                        if let Some(port) = screen_port {
                            live.screen_port = Some(port);
                        }
                        live.caps = update.caps.clone();
                    }
                }
                // ADR-079: re-evaluated against the current screen viewer
                // (whose caps may just have changed), never this peer alone.
                self.refresh_screen_codec();
                self.emit(UiEvent::PeerCapsChanged {
                    device_id: peer.to_string(),
                    caps: update.caps.clone(),
                    features,
                });
                if let Some(lan_ips_str) =
                    update.caps.iter().find_map(|c| c.strip_prefix("lanips="))
                {
                    let can_promote = self.peer_on_overlay(peer);
                    if can_promote {
                        let ips = parse_valid_lan_promotion_ips(lan_ips_str);
                        if ips.is_empty() {
                            return Ok(());
                        }
                        let node = self.clone_handle();
                        let peer_cloned = peer.clone();
                        let Some(guard) = self.shared.lan_promotions.try_begin(peer) else {
                            debug!(peer = %peer, "lan promotion already in flight");
                            return Ok(());
                        };
                        let delay =
                            super::lan_promotion_delay(self.shared.identity.device_id(), peer);
                        tokio::spawn(async move {
                            let _guard = guard;
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                            for ip in ips {
                                if !node.peer_on_overlay(&peer_cloned) {
                                    debug!(peer = %peer_cloned, "peer already promoted; skip lan probe");
                                    break;
                                }
                                let disc_port = node
                                    .shared
                                    .discovered
                                    .lock()
                                    .expect("discovered")
                                    .get(peer_cloned.as_str())
                                    .filter(|d| {
                                        d.port != 0 && d.addrs.iter().any(|a| a == &ip.to_string())
                                    })
                                    .map(|d| d.port);
                                let route_port = route_addr(
                                    &crate::store::load_routes(&node.shared.cfg.data_dir),
                                    peer_cloned.as_str(),
                                )
                                .filter(|sa| sa.ip() == ip)
                                .map(|sa| sa.port());
                                let target_port = adv_ctrl_port
                                    .or(disc_port)
                                    .or(route_port)
                                    .unwrap_or(tetherly_net::CONTROL_PORT);
                                let target_addr = SocketAddr::new(ip, target_port);
                                if let Ok(Ok(stream)) = tokio::time::timeout(
                                    std::time::Duration::from_millis(200),
                                    tokio::net::TcpStream::connect(target_addr),
                                )
                                .await
                                {
                                    let _ = stream.set_nodelay(true);
                                    info!(peer = %peer_cloned, %target_addr, "lan probe succeeded; promoting from overlay to direct lan");
                                    if let Some(sess) = node
                                        .dial_lan_promotion(stream, target_addr, &peer_cloned)
                                        .await
                                    {
                                        node.attach(sess).await;
                                        if node.input_channel_open().await {
                                            let _ = node.open_input(&peer_cloned).await;
                                        }
                                        break;
                                    }
                                }
                            }
                        });
                    }
                }
            }
            SessionEvent::ResourceHandoff(h) => {
                self.receive_resource_handoff(peer, h);
            }
            SessionEvent::MediaCommand(cmd) => {
                self.receive_media_command(peer, cmd);
            }
            SessionEvent::MediaState(st) => {
                self.receive_media_state(peer, st);
            }
            SessionEvent::BatteryState(st) => {
                self.receive_battery_state(peer, st);
            }
            SessionEvent::LocateRequest(r) => {
                self.receive_locate_request(peer, r);
            }
            SessionEvent::LocateStop(s) => {
                self.receive_locate_stop(peer, s);
            }
            SessionEvent::ActionListReq(r) => {
                self.receive_action_list_req(peer, r);
            }
            SessionEvent::ActionListResp(r) => {
                self.receive_action_list_resp(peer, r);
            }
            SessionEvent::ActionTrigger(t) => {
                self.receive_action_trigger(peer, t);
            }
            SessionEvent::ActionResult(res) => {
                self.receive_action_result(peer, res);
            }
            SessionEvent::FocusState(st) => {
                self.receive_focus_state(peer, st);
            }
            SessionEvent::FocusSyncReq(req) => {
                self.receive_focus_sync_req(peer, req);
            }
            SessionEvent::TopologyState(st) => {
                self.receive_topology_state(peer, st);
            }
            SessionEvent::TopologySyncReq(req) => {
                self.receive_topology_sync_req(peer, req);
            }
            SessionEvent::InputTunnelRequest(req) => {
                self.receive_input_tunnel_request(peer, req).await;
            }
            SessionEvent::InputTunnelResp(resp) => {
                self.receive_input_tunnel_resp(peer, resp).await;
            }
            SessionEvent::InputTunnelRelease(rel) => {
                self.receive_input_tunnel_release(peer, rel).await;
            }
            SessionEvent::InputTunnelHeartbeat(hb) => {
                self.receive_input_tunnel_heartbeat(peer, hb);
            }
            SessionEvent::RemoteSessionRequest(req) => {
                self.receive_remote_session_request(peer, req).await;
            }
            SessionEvent::RemoteSessionResp(resp) => {
                self.receive_remote_session_resp(peer, resp).await;
            }
            SessionEvent::RemoteSessionClose(close) => {
                self.receive_remote_session_close(peer, close).await;
            }
            SessionEvent::VirtualDisplayAnnounce(ann) => {
                self.receive_virtual_display_announce(peer, ann);
            }
            SessionEvent::VirtualDisplayAttach(att) => {
                self.receive_virtual_display_attach(peer, att).await;
            }
            SessionEvent::VirtualDisplayDetach(det) => {
                self.receive_virtual_display_detach(peer, det).await;
            }
            SessionEvent::VirtualDisplayFrameAck(ack) => {
                self.receive_virtual_display_frame_ack(peer, ack);
            }
            SessionEvent::AudioRoutingAnnounce(ann) => {
                self.receive_audio_routing_announce(peer, ann);
            }
            SessionEvent::AudioRoutingAttach(att) => {
                self.receive_audio_routing_attach(peer, att).await;
            }
            SessionEvent::AudioRoutingDetach(det) => {
                self.receive_audio_routing_detach(peer, det).await;
            }
            SessionEvent::AudioRoutingChunk(chunk) => {
                self.receive_audio_routing_chunk(peer, chunk);
            }
            SessionEvent::CameraAnnounce(ann) => {
                self.receive_camera_announce(peer, ann);
            }
            SessionEvent::CameraAttach(att) => {
                self.receive_camera_attach(peer, att).await;
            }
            SessionEvent::CameraDetach(det) => {
                self.receive_camera_detach(peer, det).await;
            }
            SessionEvent::CameraFrameChunk(chunk) => {
                self.receive_camera_frame_chunk(peer, chunk);
            }
            SessionEvent::MicAnnounce(ann) => {
                self.receive_mic_announce(peer, ann);
            }
            SessionEvent::MicAttach(att) => {
                self.receive_mic_attach(peer, att).await;
            }
            SessionEvent::MicDetach(det) => {
                self.receive_mic_detach(peer, det).await;
            }
            SessionEvent::MicAudioChunk(chunk) => {
                self.receive_mic_audio_chunk(peer, chunk);
            }
            SessionEvent::BenchRequest(req) => {
                self.receive_bench_request(peer, req).await;
            }
            SessionEvent::BenchAccept(acc) => {
                self.receive_bench_accept(peer, acc).await;
            }
            SessionEvent::BenchData(data) => {
                self.receive_bench_data(peer, data);
            }
            SessionEvent::BenchReport(rep) => {
                self.receive_bench_report(peer, rep).await;
            }
            SessionEvent::DragControl(msg) => {
                self.receive_drag_control(peer, msg).await;
            }
            SessionEvent::Shelf(msg) => {
                self.receive_shelf(peer, msg).await;
            }
            SessionEvent::Unknown(_) => {}
        }
        Ok(())
    }

    /// True while the live session to `peer` runs over overlay or relay (promotable to LAN).
    fn peer_on_overlay(&self, peer: &DeviceId) -> bool {
        self.shared
            .live
            .lock()
            .expect("live")
            .get(peer)
            .is_some_and(|p| matches!(p.path, PathKind::Overlay | PathKind::Relay))
    }

    /// Handshake for an overlay→LAN promotion on an already-connected probe
    /// stream. `None` on failure; the overlay session stays in place.
    /// Bounded by the reconnect timeout rather than the 20 s session
    /// handshake timeout: a half-open promotion otherwise leaves the peer on
    /// a dead LAN path (dropping our overlay reconnects) for 20 s.
    async fn dial_lan_promotion(
        &self,
        stream: tokio::net::TcpStream,
        target_addr: SocketAddr,
        expected: &DeviceId,
    ) -> Option<ActiveSession> {
        // No handshake (and no Noise state) for a peer we would drop anyway.
        if self.is_blocked(expected.as_str()) {
            return None;
        }
        let mut cfg = self.session_config_inner(true);
        cfg.pin = None;
        cfg.handshake_timeout = super::RECONNECT_CONNECT_TIMEOUT;
        let sess = tetherly_net::dial_session(stream, target_addr, &cfg)
            .await
            .ok()?;
        // `lanips` is peer-supplied and DHCP leases move: only the identity
        // proven by the handshake decides whose session this is.
        if sess.peer_id != *expected {
            warn!(
                expected = %expected,
                reached = %sess.peer_id,
                %target_addr,
                "lan promotion reached a different device; dropped"
            );
            return None;
        }
        if self.is_blocked(sess.peer_id.as_str()) {
            warn!(peer = %sess.peer_id, %target_addr, "lan promotion aborted: peer is blocked");
            return None;
        }
        Some(sess)
    }

    pub fn control_port(&self) -> u16 {
        self.shared.bound_control.load(Ordering::SeqCst)
    }

    /// The node's data directory (identity, stores, `api.token`).
    pub fn data_dir(&self) -> &std::path::Path {
        &self.shared.cfg.data_dir
    }

    /// Loopback UI API port. Reads the port actually bound by `run()`; falls
    /// back to the configured value before the UI is up, and 0 when this node
    /// serves no UI (tests, or a second node launched with `--ui-port 0`).
    pub fn ui_port(&self) -> u16 {
        let bound = self.shared.bound_ui.load(Ordering::SeqCst);
        if bound != 0 {
            bound
        } else {
            self.shared.cfg.ui_port
        }
    }

    pub fn file_port(&self) -> u16 {
        self.shared.bound_file.load(Ordering::SeqCst)
    }

    pub fn control_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.control_port()))
    }

    pub fn file_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.file_port()))
    }

    /// Whether the host screen channel is currently congested (ADR-080).
    pub fn is_screen_congested(&self) -> bool {
        self.shared
            .screen_engine
            .lock()
            .expect("screen")
            .is_congested()
    }

    /// Sets an explicit congestion override for testing and deterministic simulation (v2.37 / ADR-123).
    pub fn set_screen_congestion_override(&self, forced: Option<bool>) {
        if let Ok(mut engine) = self.shared.screen_engine.lock() {
            engine.set_congested_override(forced);
        }
    }
}

/// Single-flight gate for `restart_daemon` (see `restart_daemon` for why).
static RESTART_IN_PROGRESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

struct RestartInProgressGuard<'a> {
    flag: &'a std::sync::atomic::AtomicBool,
    armed: bool,
}

impl RestartInProgressGuard<'_> {
    fn commit(mut self) {
        self.armed = false;
    }
}

impl Drop for RestartInProgressGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(false, Ordering::SeqCst);
        }
    }
}

fn acquire_restart_guard(
    flag: &std::sync::atomic::AtomicBool,
) -> Result<RestartInProgressGuard<'_>, String> {
    if flag
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("restart already in progress".to_string());
    }
    Ok(RestartInProgressGuard { flag, armed: true })
}

/// The primary directory a replacement binary may be staged into. On Windows
/// under `LocalSystem`, this is `%ProgramData%\Tetherly\updates` (SYSTEM/Admin
/// owned); elsewhere it lives under the daemon's data dir.
fn update_staging_dir(data_dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    crate::store::ensure_updates_dir(data_dir).map_err(|e| {
        let dir = crate::store::resolve_system_updates_dir(data_dir);
        format!("cannot secure update staging directory {dir:?}: {e}")
    })
}

fn verify_tree_within_root(root: &std::path::Path, target: &std::path::Path) -> Result<(), String> {
    crate::store::verify_system_security_if_needed(root)
        .map_err(|e| format!("staging root failed security verification: {e}"))?;
    let mut cur = target.parent();
    while let Some(dir) = cur {
        if dir == root {
            break;
        }
        crate::store::verify_system_security_if_needed(dir)
            .map_err(|e| format!("staging subdirectory failed security verification: {e}"))?;
        cur = dir.parent();
    }
    crate::store::verify_system_security_if_needed(target)
        .map_err(|e| format!("replacement binary failed security verification: {e}"))
}

fn validate_replacement_binary(
    data_dir: &std::path::Path,
    rep: &str,
) -> Result<std::path::PathBuf, String> {
    let rep_path = std::path::PathBuf::from(rep);
    if rep_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir) || c.as_os_str() == "..")
    {
        return Err("replacement binary path must not contain '..' components".to_string());
    }
    let sym = std::fs::symlink_metadata(&rep_path)
        .map_err(|_| format!("replacement binary not found at {:?}", rep_path))?;
    if sym.file_type().is_symlink() || !sym.is_file() {
        return Err(format!(
            "replacement binary must be a regular non-symlink file at {:?}",
            rep_path
        ));
    }
    #[cfg(windows)]
    if crate::store::is_windows_reparse_point(&rep_path).unwrap_or(true) {
        return Err(format!(
            "replacement binary must not be a reparse point at {:?}",
            rep_path
        ));
    }

    // Security gate: the replacement must live inside the daemon's own
    // update staging directory (or, for legacy deploy.sh/PowerShell operators,
    // an already-hardened SYSTEM/Admin-owned `<data_dir>\updates`).
    let staging = update_staging_dir(data_dir)?;
    let canonical = rep_path
        .canonicalize()
        .map_err(|e| format!("cannot resolve replacement path {rep_path:?}: {e}"))?;
    if canonical.starts_with(&staging) && canonical != staging {
        verify_tree_within_root(&staging, &canonical)?;
        return Ok(canonical);
    }

    #[cfg(windows)]
    if crate::cred::process_runs_as_local_system() {
        let legacy_dir = data_dir.join("updates");
        if legacy_dir.is_dir() {
            crate::store::verify_windows_system_security(&legacy_dir).map_err(|e| {
                format!(
                    "replacement binary in legacy update staging directory {legacy_dir:?} failed security verification: {e}"
                )
            })?;
            let legacy_canon = legacy_dir.canonicalize().map_err(|e| {
                format!("cannot resolve legacy update staging directory {legacy_dir:?}: {e}")
            })?;
            if canonical.starts_with(&legacy_canon) && canonical != legacy_canon {
                verify_tree_within_root(&legacy_canon, &canonical)?;
                return Ok(canonical);
            }
        }
    }

    Err(format!(
        "replacement binary must be placed inside the update staging directory {:?}",
        staging
    ))
}

/// Restore the previous binary after a failed hot replacement: drop the
/// broken image and rename the backup back into place.
fn rollback_binary(old_backup: &std::path::Path, current_exe: &std::path::Path) {
    let _ = std::fs::remove_file(current_exe);
    let _ = std::fs::rename(old_backup, current_exe);
}

/// Run the freshly placed binary with `--help` and require a clean exit.
/// This exercises process creation, dynamic linking and the CLI parser —
/// the failure modes of a broken hot update — while the old daemon is
/// still alive to serve requests and roll the file back.
fn preflight_new_binary(exe: &std::path::Path) -> Result<(), String> {
    let mut child = std::process::Command::new(exe)
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("new binary failed to start: {e}"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("new binary exited with {status}"))
                };
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("new binary did not exit within 5s".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => return Err(format!("preflight wait failed: {e}")),
        }
    }
}

fn cleanup_stale_old_binaries() {
    if let Ok(exe_path) = std::env::current_exe() {
        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 60 * 60);
        if let (Some(parent), Some(stem)) = (exe_path.parent(), exe_path.file_stem()) {
            cleanup_old_binaries_in(parent, &stem.to_string_lossy(), cutoff);
        }
        #[cfg(target_os = "macos")]
        if let Some(macos_dir) = exe_path
            .parent()
            .filter(|p| p.file_name().is_some_and(|n| n == "MacOS"))
        {
            if let Some(contents_dir) = macos_dir
                .parent()
                .filter(|p| p.file_name().is_some_and(|n| n == "Contents"))
            {
                if let Some(bundle_root) = contents_dir
                    .parent()
                    .filter(|p| p.extension().is_some_and(|e| e == "app"))
                {
                    if let (Some(bundle_parent), Some(bundle_name)) =
                        (bundle_root.parent(), bundle_root.file_name())
                    {
                        cleanup_old_binaries_in(
                            bundle_parent,
                            &bundle_name.to_string_lossy(),
                            cutoff,
                        );
                    }
                }
            }
        }
    }
}

fn cleanup_old_binaries_in(parent: &std::path::Path, stem: &str, cutoff: std::time::SystemTime) {
    // Filesystems with coarse mtime granularity (whole-second ext4/overlayfs
    // mounts) can report a file created *after* `cutoff` with a truncated
    // mtime that compares *before* it. Grade "recent" with a small slack so
    // the rollback path is never deleted over a timestamp rounding artifact
    // (and so minor wall-clock skew between processes cannot brick rollback).
    const RECENT_SLACK: std::time::Duration = std::time::Duration::from_secs(2);
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            // Only ever touch this binary/bundle's own backups
            // (`tetherly.exe.old.<ts>`, `tetherly.old.<ts>`, `Tetherly.app.old.<ts>`),
            // never unrelated `.old.` entries in the same directory.
            // Recent backups are the only rollback path after a bad
            // hot replacement, so they are retained for a day.
            if !name_str.starts_with(stem) || !name_str.contains(".old.") {
                continue;
            }
            // Retain the backup if EITHER its filesystem `mtime` OR its
            // `.old.<ms>` creation suffix is within the retention window:
            // on Windows `std::fs::copy` preserves the CI build `mtime`
            // (which may already be >24h old at hot-restart time), while
            // unit tests may use synthetic non-epoch numeric suffixes.
            let mtime_recent = entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| t + RECENT_SLACK >= cutoff)
                .unwrap_or(true);
            let suffix_recent = name_str
                .rsplit_once(".old.")
                .and_then(|(_, ts)| ts.parse::<u64>().ok())
                .map(|ms| {
                    let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
                    t + RECENT_SLACK >= cutoff
                })
                .unwrap_or(false);
            if mtime_recent || suffix_recent {
                continue;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                let _ = std::fs::remove_dir_all(entry.path());
            } else {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn screen_start_send_failure_closes_ticket_window() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("screen-start-failure");
        let err = node
            .screen_start()
            .await
            .expect_err("no screen channel must fail");
        assert!(err.to_string().contains("screen"));
        assert_eq!(
            node.shared
                .screen_start_ticket
                .load(std::sync::atomic::Ordering::SeqCst)
                % 2,
            0,
            "failed start must not leave an odd refusal window open"
        );
        assert!(!node
            .shared
            .screen_start_refused
            .load(std::sync::atomic::Ordering::SeqCst));
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn screen_stop_send_failure_clears_privacy_state() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("screen-stop-failure");
        node.screen_set_privacy_mode(true, true).await.unwrap();
        let err = node
            .screen_stop()
            .await
            .expect_err("no screen channel must fail");
        assert!(err.to_string().contains("screen"));
        let privacy = node.screen_privacy_report();
        assert!(!privacy.enabled, "failed stop must clear privacy enabled");
        assert!(!privacy.lock_input, "failed stop must clear input lock");
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn screen_start_and_stop_failure_cleanup_is_deterministic() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("screen-control-failure");
        node.shared
            .screen_start_refused
            .store(true, std::sync::atomic::Ordering::SeqCst);
        node.shared
            .screen_start_ticket
            .store(6, std::sync::atomic::Ordering::SeqCst);
        let _ = node.screen_start().await;
        assert_eq!(
            node.shared
                .screen_start_ticket
                .load(std::sync::atomic::Ordering::SeqCst)
                % 2,
            0
        );
        node.screen_set_privacy_mode(true, true).await.unwrap();
        let _ = node.screen_stop().await;
        assert!(!node.screen_privacy_report().enabled);
        assert!(!node.screen_privacy_report().lock_input);
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_transfer_transition_clears_outbound_state() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("terminal-cleanup");
        let peer = DeviceId::from_id_pk(&[91u8; 32]);
        let transfer_id = "tr_terminal_cleanup".to_string();
        let (cancel_tx, _cancel_rx) = tokio::sync::oneshot::channel();
        {
            node.shared.pending_out.lock().unwrap().insert(
                transfer_id.clone(),
                OutboundFile {
                    peer: peer.clone(),
                    name: "payload.bin".into(),
                    source: OutboundSource::Bytes(vec![1, 2, 3]),
                    size: 3,
                    created_mono_ms: node.shared.clock.monotonic_ms(),
                    file_key: None,
                },
            );
            node.shared
                .transfer_cancels
                .lock()
                .unwrap()
                .insert(transfer_id.clone(), cancel_tx);
            node.shared.active_transfers.lock().unwrap().insert(
                transfer_id.clone(),
                ActiveTransfer {
                    transfer_id: transfer_id.clone(),
                    peer: peer.clone(),
                    direction: TransferDirection::Outbound,
                    filename: "payload.bin".into(),
                    total: 3,
                    transferred: 0,
                    speed_bps: 0,
                    phase: TransferPhase::Transferring,
                    error: None,
                    started_ms: 1,
                    updated_ms: 1,
                    resume_offset: None,
                    is_resumed: false,
                    last_progress_emit_ms: 0,
                },
            );
            node.shared.outbox_engine.lock().unwrap().push(OutboxEntry {
                id: format!("out_{transfer_id}"),
                transfer_id: transfer_id.clone(),
                peer: peer.to_string(),
                peer_alias: None,
                filename: "payload.bin".into(),
                size: 3,
                sha256: "a".repeat(64),
                source_path: None,
                status: OutboxStatus::InFlight,
                error: None,
                started_ms: 1,
                completed_ms: None,
                speed_bps: 0,
            });
        }

        node.set_transfer_phase(
            &transfer_id,
            TransferPhase::Failed,
            Some("send failed".into()),
        );

        assert!(node.shared.pending_out.lock().unwrap().is_empty());
        assert!(node.shared.transfer_cancels.lock().unwrap().is_empty());
        assert_eq!(
            node.transfer_by_id(&transfer_id).unwrap().phase,
            TransferPhase::Failed
        );
        assert_eq!(
            node.outbox_history(None, None, None)
                .unwrap()
                .entries
                .last()
                .unwrap()
                .status,
            OutboxStatus::Failed
        );
        assert_eq!(node.transfer_stats().failed_count, 1);
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shutdown_transitions_outbound_transfer_and_outbox_to_terminal() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("transfer-shutdown");
        let peer = DeviceId::from_id_pk(&[92u8; 32]);
        let transfer_id = "tr_shutdown_cleanup".to_string();
        node.shared.active_transfers.lock().unwrap().insert(
            transfer_id.clone(),
            ActiveTransfer {
                transfer_id: transfer_id.clone(),
                peer: peer.clone(),
                direction: TransferDirection::Outbound,
                filename: "payload.bin".into(),
                total: 3,
                transferred: 1,
                speed_bps: 10,
                phase: TransferPhase::Transferring,
                error: None,
                started_ms: 1,
                updated_ms: 1,
                resume_offset: None,
                is_resumed: false,
                last_progress_emit_ms: 0,
            },
        );
        node.shared.outbox_engine.lock().unwrap().push(OutboxEntry {
            id: format!("out_{transfer_id}"),
            transfer_id: transfer_id.clone(),
            peer: peer.to_string(),
            peer_alias: None,
            filename: "payload.bin".into(),
            size: 3,
            sha256: "b".repeat(64),
            source_path: None,
            status: OutboxStatus::InFlight,
            error: None,
            started_ms: 1,
            completed_ms: None,
            speed_bps: 10,
        });

        node.shutdown();

        let transfer = node.transfer_by_id(&transfer_id).unwrap();
        assert_eq!(transfer.phase, TransferPhase::Failed);
        assert_eq!(transfer.error.as_deref(), Some("node shutdown"));
        assert_eq!(node.transfer_stats().failed_count, 1);
        let outbox = node.outbox_history(None, None, None).unwrap();
        let entry = outbox.entries.last().unwrap();
        assert_eq!(entry.status, OutboxStatus::Failed);
        assert_eq!(entry.error.as_deref(), Some("node shutdown"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn file_listener_admission_is_global_and_shutdown_releases_every_permit() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("file-admission");
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_addr = first.local_addr().unwrap();
        let second_addr = second.local_addr().unwrap();
        let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for (listener, label) in [(first, "file"), (second, "overlay file")] {
            let started = started.clone();
            node_file_accept_loop(
                node.clone_handle(),
                listener,
                label,
                move |_node, _stream, _addr| {
                    let started = started.clone();
                    async move {
                        started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        std::future::pending::<Result<(), tetherly_net::NetError>>().await
                    }
                },
            );
        }

        let mut clients = Vec::new();
        for _ in 0..FILE_HANDLER_LIMIT {
            clients.push(tokio::net::TcpStream::connect(first_addr).await.unwrap());
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while started.load(std::sync::atomic::Ordering::SeqCst) < FILE_HANDLER_LIMIT {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("first listener should acquire the complete shared budget");
        clients.push(tokio::net::TcpStream::connect(second_addr).await.unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            started.load(std::sync::atomic::Ordering::SeqCst),
            FILE_HANDLER_LIMIT,
            "overlay listener must not exceed the LAN listener's shared budget"
        );

        node.shutdown();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while node.shared.file_admission.available_permits() != FILE_HANDLER_LIMIT {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("shutdown must cancel handlers and release all file permits");
        drop(clients);
        let _ = std::fs::remove_dir_all(dir);
    }

    // Production 2026-11-14: a promotion handshake went half-open (the peer
    // attached the LAN session, ours never completed) and sat on the 20 s
    // session HANDSHAKE_TIMEOUT. Meanwhile the peer kept the dead LAN path
    // and dropped every overlay reconnect, and the single-flight guard
    // blocked a retry. The promotion handshake must give up quickly.
    #[tokio::test]
    async fn lan_promotion_dial_gives_up_on_silent_peer() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("promo-silent");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hold = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            drop(s);
        });
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let started = std::time::Instant::now();
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            node.dial_lan_promotion(
                stream,
                addr,
                &DeviceId::parse("tdev_aaaaaaaaaaaaaaaa").unwrap(),
            ),
        )
        .await
        .expect("promotion handshake must be bounded well below 20 s");
        assert!(res.is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        hold.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P1: a LAN promotion must reach the peer it was started for, and never
    /// attach a blocked one. `lanips` is peer-supplied (and DHCP leases move),
    /// so the authenticated identity on the far end is the only proof.
    #[tokio::test(flavor = "multi_thread")]
    async fn lan_promotion_rejects_identity_mismatch_and_blocked_peer() {
        let (a, dir_a) = crate::runtime::clipboard_policy_tests::temp_test_node("promo-id-a");
        let (b, dir_b) = crate::runtime::clipboard_policy_tests::temp_test_node("promo-id-b");
        a.spawn_listeners().await.unwrap();
        b.spawn_listeners().await.unwrap();
        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        a.set_pin(pin);
        b.set_pin(pin);
        a.dial(b.control_addr()).await.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !(a.is_trusted(b.identity().device_id()) && b.is_trusted(a.identity().device_id())) {
            assert!(
                std::time::Instant::now() < deadline,
                "pairing never completed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let b_id = b.identity().device_id().clone();
        let b_addr = b.control_addr();
        let probe = || async { tokio::net::TcpStream::connect(b_addr).await.unwrap() };

        let stranger = DeviceId::parse("tdev_aaaaaaaaaaaaaaaa").unwrap();
        assert!(
            a.dial_lan_promotion(probe().await, b_addr, &stranger)
                .await
                .is_none(),
            "promotion for another device must not yield b's session"
        );
        assert!(
            a.dial_lan_promotion(probe().await, b_addr, &b_id)
                .await
                .is_some(),
            "promotion to the expected peer succeeds"
        );
        a.block_peer(b_id.as_str(), None).await.unwrap();
        assert!(
            a.dial_lan_promotion(probe().await, b_addr, &b_id)
                .await
                .is_none(),
            "a blocked peer must never be attached via promotion"
        );
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    /// Review R1: blocking cut only the control session; the input (45719)
    /// and screen (45720) listeners still accepted the blocked, still-trusted
    /// peer — letting it inject keyboard/mouse or hijack the viewer slot. The
    /// dial side must also refuse a channel that authenticates as a device
    /// other than the one it was opened for.
    #[tokio::test(flavor = "multi_thread")]
    async fn input_and_screen_channels_refuse_blocked_or_unexpected_peers() {
        let (a, dir_a) = crate::runtime::clipboard_policy_tests::temp_test_node("chan-block-a");
        let (b, dir_b) = crate::runtime::clipboard_policy_tests::temp_test_node("chan-block-b");
        a.spawn_listeners().await.unwrap();
        b.spawn_listeners().await.unwrap();
        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        a.set_pin(pin);
        b.set_pin(pin);
        a.dial(b.control_addr()).await.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !(a.is_trusted(b.identity().device_id()) && b.is_trusted(a.identity().device_id())) {
            assert!(
                std::time::Instant::now() < deadline,
                "pairing never completed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        // Dial side: a live entry claiming to be another device but routed to
        // b must not yield b's channel.
        let stranger = DeviceId::from_id_pk(&[77u8; 32]);
        let mut fake = test_live_peer(&stranger, &b.control_addr().to_string());
        fake.input_port = Some(b.input_addr().port());
        fake.screen_port = Some(b.screen_addr().port());
        a.shared.live.lock().unwrap().insert(stranger.clone(), fake);
        assert!(
            a.open_input(&stranger).await.is_err(),
            "input to the wrong device"
        );
        assert!(a.shared.input_peer.lock().unwrap().is_none());
        assert!(
            a.open_screen(&stranger).await.is_err(),
            "screen to the wrong device"
        );
        assert!(a.shared.screen_peer.lock().unwrap().is_none());
        a.shared.live.lock().unwrap().remove(&stranger);

        // Accept side: b blocks a; a's direct channel dials must not attach.
        b.block_peer(a.identity().device_id().as_str(), None)
            .await
            .unwrap();
        let mut held = Vec::new();
        for screen in [false, true] {
            let addr = if screen {
                b.screen_addr()
            } else {
                b.input_addr()
            };
            let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let mut cfg = a.session_config_inner(true);
            cfg.pin = None;
            cfg.screen_only = screen;
            // Keep the dialer side open: a dropped socket would make b's
            // loop exit on EOF and mask a missing admission check.
            held.push(tetherly_net::session::dial_session(stream, addr, &cfg).await);
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            b.shared.input_peer.lock().unwrap().is_none(),
            "blocked peer attached an input channel"
        );
        assert!(
            b.shared.screen_peer.lock().unwrap().is_none(),
            "blocked peer attached a screen channel"
        );
        drop(held);
        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    /// §120 P2: `dial_peer` wrapped each candidate in a flat 2 s timeout that
    /// also covered the (PIN/Argon2) handshake, so a slow-but-healthy path was
    /// reported unreachable — and the cancel could land after the handshake
    /// had already completed on the far side.
    #[tokio::test]
    async fn dial_peer_by_id_survives_a_slow_path() {
        let (a, dir_a) = crate::runtime::clipboard_policy_tests::temp_test_node("slow-dial-a");
        let (b, dir_b) = crate::runtime::clipboard_policy_tests::temp_test_node("slow-dial-b");
        a.spawn_listeners().await.unwrap();
        b.spawn_listeners().await.unwrap();
        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        a.set_pin(pin);
        b.set_pin(pin);
        // A relay that answers the TCP connect at once but forwards bytes only
        // after 2.5 s — a congested or relayed path.
        let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay.local_addr().unwrap();
        let upstream = b.control_addr();
        tokio::spawn(async move {
            while let Ok((mut down, _)) = relay.accept().await {
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
                    if let Ok(mut up) = tokio::net::TcpStream::connect(upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut down, &mut up).await;
                    }
                });
            }
        });
        let b_id = b.identity().device_id().to_string();
        crate::store::remember_route(&a.shared.cfg.data_dir, &b_id, &relay_addr.to_string())
            .unwrap();
        let res = a.dial_peer(&b_id).await;
        assert_eq!(res.ok(), Some(relay_addr), "slow but healthy path rejected");
        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    /// §120 P2: the H.264 decision was one global flag overwritten by *any*
    /// peer's caps update, so a zstd-only peer re-advertising could drop the
    /// stream to an H.264 viewer (and vice versa). It follows the viewer.
    #[tokio::test]
    async fn screen_codec_follows_the_viewer_not_the_last_caps_update() {
        let (node, dir, _clock) = crate::runtime::clipboard_policy_tests::temp_test_node_tweaked(
            "codec-viewer",
            1000,
            |c| c.screen_codec_h264 = true,
        );
        let viewer = DeviceId::from_id_pk(&[41u8; 32]);
        let other = DeviceId::from_id_pk(&[42u8; 32]);
        let mut v = test_live_peer(&viewer, "127.0.0.1:1");
        v.caps = vec!["screencodecs=zstd,h264".into()];
        let mut o = test_live_peer(&other, "127.0.0.1:2");
        o.caps = vec!["screencodecs=zstd".into()];
        node.shared.live.lock().unwrap().insert(viewer.clone(), v);
        node.shared.live.lock().unwrap().insert(other.clone(), o);
        let sel = node.shared.screen_encode_codec.clone().unwrap();

        *node.shared.screen_peer.lock().unwrap() = Some(viewer.clone());
        node.refresh_screen_codec();
        assert_eq!(sel.active_name(), "h264");
        // The other peer's caps change must not flip the viewer's codec.
        node.refresh_screen_codec();
        assert_eq!(sel.active_name(), "h264");
        *node.shared.screen_peer.lock().unwrap() = Some(other.clone());
        node.refresh_screen_codec();
        assert_eq!(sel.active_name(), "zstd");
        *node.shared.screen_peer.lock().unwrap() = None;
        node.refresh_screen_codec();
        assert_eq!(sel.active_name(), "zstd");
        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_live_peer(id: &DeviceId, addr: &str) -> LivePeer {
        LivePeer {
            device_id: id.clone(),
            name: "peer".into(),
            platform: "test".into(),
            addr: addr.parse().unwrap(),
            handshake_hash: [0u8; 32],
            file_port: None,
            input_port: None,
            screen_port: None,
            caps: Vec::new(),
            path: PathKind::Lan,
            rtt_ms: None,
            last_seen_ms: 0,
        }
    }

    // P0-2: the keepalive held a strong clone of the session sender, so
    // removing/replacing the registration (forget, block, reconnect) never
    // closed the channel — the old session lived on as a pinging zombie.
    #[tokio::test]
    async fn session_channel_closes_when_registration_is_dropped_despite_keepalive() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("keepalive-weak");
        let peer = DeviceId::from_id_pk(&[41u8; 32]);
        let (tx, mut rx) = mpsc::channel::<InnerFrame>(SESSION_QUEUE_DEPTH);
        node.spawn_session_keepalive(&peer, &tx);
        drop(tx);
        let closed = tokio::time::timeout(std::time::Duration::from_secs(4), async {
            loop {
                if rx.recv().await.is_none() {
                    break;
                }
            }
        })
        .await;
        assert!(
            closed.is_ok(),
            "keepalive must not keep the session channel open"
        );
        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // P0-2: ownership was decided by peer address. A replaced session that
    // exits later (same addr, e.g. a re-dial through the same NAT mapping)
    // would tear down its successor's registration and emit a false PeerDown.
    #[tokio::test]
    async fn replaced_session_exit_does_not_release_its_successor() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("sess-owner");
        let peer = DeviceId::from_id_pk(&[42u8; 32]);
        let (old_tx, _old_rx) = mpsc::channel::<InnerFrame>(4);
        let old_weak = old_tx.downgrade();
        assert!(node
            .register_session(test_live_peer(&peer, "10.0.0.2:5000"), old_tx)
            .await
            .is_none());
        let (new_tx, _new_rx) = mpsc::channel::<InnerFrame>(4);
        let new_weak = new_tx.downgrade();
        let replaced = node
            .register_session(test_live_peer(&peer, "10.0.0.2:5000"), new_tx)
            .await;
        assert!(replaced.is_some());
        drop(replaced);

        assert!(
            !node.release_session(&peer, &old_weak).await,
            "a superseded session must not own the registration"
        );
        assert!(node.shared.live.lock().unwrap().contains_key(&peer));
        assert!(node.shared.sessions.lock().await.contains_key(&peer));

        assert!(node.release_session(&peer, &new_weak).await);
        assert!(!node.shared.live.lock().unwrap().contains_key(&peer));
        assert!(!node.shared.sessions.lock().await.contains_key(&peer));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_restart_rejects_replacement_outside_staging() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("restart-gate");
        // A file that exists but is outside the daemon-managed staging
        // directory must be refused: the loopback HTTP surface must never be
        // able to point the daemon at an arbitrary executable.
        let outside = dir.join("evil.bin");
        std::fs::write(&outside, b"not-a-binary").unwrap();
        let err = node
            .restart_daemon(Some(outside.to_str().unwrap()), Some(0))
            .unwrap_err();
        assert!(
            err.contains("update staging directory"),
            "unexpected error: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_guard_releases_gate_even_on_panic() {
        let gate = std::sync::atomic::AtomicBool::new(false);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = super::acquire_restart_guard(&gate).expect("acquire restart guard");
            assert!(super::acquire_restart_guard(&gate).is_err());
            panic!("simulated panic during restart");
        }));
        assert!(res.is_err());
        let reacquired = super::acquire_restart_guard(&gate)
            .expect("RAII Drop guard must release restart gate after panic");
        drop(reacquired);
    }

    #[test]
    fn rollback_binary_restores_backup_over_broken_replacement() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-rollback-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let live = dir.join("tetherly.exe");
        let backup = dir.join("tetherly.exe.old.12345");
        std::fs::write(&live, b"broken-new-binary").unwrap();
        std::fs::write(&backup, b"healthy-old-binary").unwrap();

        super::rollback_binary(&backup, &live);
        assert_eq!(std::fs::read(&live).unwrap(), b"healthy-old-binary");
        assert!(!backup.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_replacement_binary_enforces_staging_and_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-rep-val-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let outside = dir.join("outside.exe");
        std::fs::write(&outside, b"bad").unwrap();
        let err_out =
            super::validate_replacement_binary(&dir, outside.to_str().unwrap()).unwrap_err();
        assert!(err_out.contains("update staging directory"), "{err_out}");

        let staging = super::update_staging_dir(&dir).unwrap();
        let staged = staging.join("tetherly-v9.9.9.exe");
        std::fs::write(&staged, b"good").unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        let trav_raw = format!("{}{sep}..{sep}outside.exe", staging.display());
        let err_trav = super::validate_replacement_binary(&dir, &trav_raw).unwrap_err();
        assert!(err_trav.contains(".."), "{err_trav}");

        let trav_plain = format!("{}{sep}updates{sep}..{sep}outside.exe", dir.display());
        let err_trav_p = super::validate_replacement_binary(&dir, &trav_plain).unwrap_err();
        assert!(err_trav_p.contains(".."), "{err_trav_p}");

        let resolved = super::validate_replacement_binary(&dir, staged.to_str().unwrap()).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&staged).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_requested_exit_code_defaults_zero_and_persists_through_shutdown() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("exit-code-persist");
        assert_eq!(node.requested_exit_code(), 0);
        node.shared
            .requested_exit_code
            .store(crate::platform::EXIT_HOT_RESTART, Ordering::SeqCst);
        node.shutdown();
        assert_eq!(
            node.requested_exit_code(),
            crate::platform::EXIT_HOT_RESTART
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_daemon_restart_report_dto() {
        let rep = crate::uihttp::DaemonRestartReport {
            ok: true,
            action: "restarted".into(),
            old_pid: 1234,
            new_pid: 5678,
            message: "daemon spawned".into(),
            timestamp_ms: 100000,
        };
        let json = serde_json::to_string(&rep).unwrap();
        let decoded: crate::uihttp::DaemonRestartReport = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, rep);
    }

    #[test]
    fn test_cleanup_stale_old_binaries() {
        let tmp = std::env::temp_dir().join(format!(
            "tetherly_test_cleanup_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let old1 = tmp.join("tetherly.exe.old.12345");
        let old2 = tmp.join("tetherly.old.67890");
        let keep = tmp.join("tetherly.exe");
        let unrelated = tmp.join("notes.old.txt");
        let recent_backup = tmp.join("tetherly.exe.old.99999999");
        // The cutoff is taken before creating the fixtures, so every file
        // created afterwards counts as "recent" unless its mtime is rewound.
        let cutoff = std::time::SystemTime::now();
        let stale = cutoff - std::time::Duration::from_secs(3600);
        for f in [&old1, &old2, &keep, &unrelated, &recent_backup] {
            std::fs::write(f, b"x").unwrap();
        }

        // Backups older than the retention window are removed; recent
        // backups (the rollback path) and unrelated files survive.
        for f in [&old1, &old2] {
            std::fs::File::options()
                .write(true)
                .open(f)
                .unwrap()
                .set_modified(stale)
                .unwrap();
        }

        super::cleanup_old_binaries_in(&tmp, "tetherly", cutoff);

        assert!(!old1.exists());
        assert!(!old2.exists());
        assert!(keep.exists());
        assert!(unrelated.exists());
        assert!(recent_backup.exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // Remediation residual: multi-peer partial failure. One live peer's send
    // queue is full while the other is healthy: the aggregate report must
    // carry the per-peer outcome, the failed peer's transfer must reach the
    // same terminal cleanup as a single-target failure (Failed phase,
    // pending_out cleared, outbox Failed), and the healthy peer's dispatch
    // must be untouched.
    #[tokio::test]
    async fn multi_peer_file_dispatch_isolates_queue_full_failure_to_its_peer() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("multi-partial-fail");
        let fail_peer = DeviceId::from_id_pk(&[201u8; 32]);
        let ok_peer = DeviceId::from_id_pk(&[202u8; 32]);

        // The failing peer is live but its outbound queue is full, so
        // `send_to` surfaces the queue-full error on the offer.
        let (full_tx, _full_rx) = mpsc::channel::<InnerFrame>(SESSION_QUEUE_DEPTH);
        node.register_session(test_live_peer(&fail_peer, "127.0.0.1:11"), full_tx.clone())
            .await;
        for i in 0..SESSION_QUEUE_DEPTH {
            full_tx
                .try_send(ping(1_000 + i as u64))
                .expect("fill the queue exactly to depth");
        }

        // The healthy peer is live with an empty queue.
        let (ok_tx, mut ok_rx) = mpsc::channel::<InnerFrame>(SESSION_QUEUE_DEPTH);
        node.register_session(test_live_peer(&ok_peer, "127.0.0.1:12"), ok_tx)
            .await;

        let report = node
            .offer_and_send_bytes_multi(
                &crate::store::TargetSelector::AllOnline,
                "multi.bin",
                b"multi-payload",
            )
            .await
            .expect("aggregate dispatch must report instead of failing");

        // (4) Aggregate counts: one success, one failure, nothing skipped.
        assert_eq!(report.target_count, 2);
        assert_eq!(report.success_count, 1);
        assert_eq!(report.failed_count, 1);
        assert_eq!(report.skipped_offline_count, 0);

        // (1) The queue-full peer's dispatch item failed with the send error.
        let failed = report
            .dispatches
            .iter()
            .find(|d| d.peer == fail_peer.to_string())
            .expect("queue-full peer must be reported");
        assert!(!failed.success);
        let queue_full_err = "json: peer busy; send queue full";
        assert_eq!(failed.error.as_deref(), Some(queue_full_err));
        let failed_tid = failed
            .transfer_id
            .clone()
            .expect("failed dispatch keeps its transfer id");

        // (2) The failed peer's transfer reached the terminal state: Failed
        // phase, pending_out cleaned, outbox entry Failed.
        let failed_transfer = node
            .transfer_by_id(&failed_tid)
            .expect("failed transfer retained for reporting");
        assert_eq!(failed_transfer.phase, TransferPhase::Failed);
        assert_eq!(failed_transfer.error.as_deref(), Some(queue_full_err));
        assert!(
            !node
                .shared
                .pending_out
                .lock()
                .expect("pending")
                .contains_key(&failed_tid),
            "failed dispatch must not leave a pending outbound entry"
        );
        let outbox = node.outbox_history(None, None, None).unwrap();
        let failed_entry = outbox
            .entries
            .iter()
            .find(|e| e.transfer_id == failed_tid)
            .expect("outbox entry for the failed peer");
        assert_eq!(failed_entry.status, OutboxStatus::Failed);
        assert_eq!(failed_entry.error.as_deref(), Some(queue_full_err));

        // (3) The healthy peer's dispatch is unaffected: item ok, offer frame
        // queued, transfer still Transferring with pending_out intact and an
        // InFlight outbox entry.
        let ok = report
            .dispatches
            .iter()
            .find(|d| d.peer == ok_peer.to_string())
            .expect("healthy peer must be reported");
        assert!(ok.success);
        assert!(ok.error.is_none());
        let ok_tid = ok
            .transfer_id
            .clone()
            .expect("successful dispatch keeps its transfer id");
        let ok_transfer = node
            .transfer_by_id(&ok_tid)
            .expect("active transfer for the healthy peer");
        assert_eq!(ok_transfer.phase, TransferPhase::Transferring);
        assert!(node
            .shared
            .pending_out
            .lock()
            .expect("pending")
            .contains_key(&ok_tid));
        let ok_entry = outbox
            .entries
            .iter()
            .find(|e| e.transfer_id == ok_tid)
            .expect("outbox entry for the healthy peer");
        assert_eq!(ok_entry.status, OutboxStatus::InFlight);
        let frame = ok_rx
            .try_recv()
            .expect("offer frame queued for the healthy peer");
        assert_eq!(frame.ty, tetherly_core::frame::TYPE_FILE_OFFER);

        // Exactly one failure counted overall.
        assert_eq!(node.transfer_stats().failed_count, 1);

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lanips_promotion_filters_invalid_and_caps_addresses() {
        let raw = "127.0.0.1, ::1, 0.0.0.0, ::, 224.0.0.1, ff02::1, 255.255.255.255, \
                   8.8.8.8, 1.1.1.1, 100.64.0.1, 10.144.144.5, 2001:db8::1, not-an-ip, \
                   192.168.1.10, 192.168.1.10, 10.0.0.1, 172.16.0.2, 169.254.1.2, \
                   fd12:3456:789a::1, fe80::1, 192.168.2.1, 192.168.2.2, 192.168.2.3, 192.168.2.4";
        let parsed = super::parse_valid_lan_promotion_ips(raw);
        assert_eq!(parsed.len(), super::MAX_LAN_PROMOTION_IPS);
        let expected: Vec<std::net::IpAddr> = vec![
            "192.168.1.10".parse::<std::net::IpAddr>().unwrap(),
            "10.0.0.1".parse::<std::net::IpAddr>().unwrap(),
            "172.16.0.2".parse::<std::net::IpAddr>().unwrap(),
            "169.254.1.2".parse::<std::net::IpAddr>().unwrap(),
            "fd12:3456:789a::1".parse::<std::net::IpAddr>().unwrap(),
            "fe80::1".parse::<std::net::IpAddr>().unwrap(),
            "192.168.2.1".parse::<std::net::IpAddr>().unwrap(),
            "192.168.2.2".parse::<std::net::IpAddr>().unwrap(),
        ];
        assert_eq!(parsed, expected);
    }

    #[test]
    fn peer_down_preserves_unrelated_peer_roaming_seat() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("peer-down-seat");
        let peer_a = DeviceId::from_id_pk(&[11u8; 32]);
        let peer_b = DeviceId::from_id_pk(&[22u8; 32]);

        *node.shared.input_peer.lock().unwrap() = Some(peer_b.clone());
        *node.shared.input_seat.lock().unwrap() = Some(tetherly_core::CursorSeat::Remote);

        // Unrelated peer A going down must not clobber peer B's roaming seat.
        node.clear_input_seat_if_owned_by(&peer_a);
        assert_eq!(
            *node.shared.input_seat.lock().unwrap(),
            Some(tetherly_core::CursorSeat::Remote)
        );
        assert_eq!(
            *node.shared.input_peer.lock().unwrap(),
            Some(peer_b.clone())
        );

        // Active peer B going down clears its own roaming seat while
        // preserving `input_peer` so `server_pump` can run grace/rescue teardown.
        node.clear_input_seat_if_owned_by(&peer_b);
        assert_eq!(*node.shared.input_seat.lock().unwrap(), None);
        assert_eq!(
            *node.shared.input_peer.lock().unwrap(),
            Some(peer_b.clone())
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pairing_consumes_pin_and_records_peer_paired_audit() {
        let (a, dir_a) = crate::runtime::clipboard_policy_tests::temp_test_node("pair-consume-a");
        let (b, dir_b) = crate::runtime::clipboard_policy_tests::temp_test_node("pair-consume-b");
        a.spawn_listeners().await.unwrap();
        b.spawn_listeners().await.unwrap();

        let mut rx_a = a.subscribe();
        let mut rx_b = b.subscribe();
        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        a.set_pin(pin);
        b.set_pin(pin);
        assert!(a.pin_if_fresh().is_some());
        assert!(b.pin_if_fresh().is_some());

        a.dial(b.control_addr()).await.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !(a.is_trusted(b.identity().device_id()) && b.is_trusted(a.identity().device_id())) {
            assert!(
                std::time::Instant::now() < deadline,
                "pairing never completed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        assert!(a.pin_if_fresh().is_none(), "outbound PIN must be consumed");
        assert!(!a.pin_report().active);
        assert!(b.pin_if_fresh().is_none(), "inbound PIN must be consumed");
        assert!(!b.pin_report().active);

        let mut saw_a_revoked = false;
        while let Ok(ev) = rx_a.try_recv() {
            if matches!(
                ev,
                crate::events::UiEvent::PinStateChanged { active: false }
            ) {
                saw_a_revoked = true;
            }
        }
        let mut saw_b_revoked = false;
        while let Ok(ev) = rx_b.try_recv() {
            if matches!(
                ev,
                crate::events::UiEvent::PinStateChanged { active: false }
            ) {
                saw_b_revoked = true;
            }
        }
        assert!(
            saw_a_revoked,
            "outbound side should emit PinStateChanged {{ active: false }}"
        );
        assert!(
            saw_b_revoked,
            "inbound side should emit PinStateChanged {{ active: false }}"
        );

        let a_audit = a.audit_report(
            Some(crate::runtime::audit::AuditCategory::Security),
            None,
            Some(20),
            None,
        );
        assert!(a_audit.entries.iter().any(|e| {
            e.action == "peer_paired"
                && e.target.as_deref() == Some(b.identity().device_id().as_str())
                && e.success
        }));

        let b_audit = b.audit_report(
            Some(crate::runtime::audit::AuditCategory::Security),
            None,
            Some(20),
            None,
        );
        assert!(b_audit.entries.iter().any(|e| {
            e.action == "peer_paired"
                && e.target.as_deref() == Some(a.identity().device_id().as_str())
                && e.success
        }));

        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_handshake_does_not_consume_new_pin_or_duplicate_peer_paired() {
        let (a, dir_a) = crate::runtime::clipboard_policy_tests::temp_test_node("pair-resume-a");
        let (b, dir_b) = crate::runtime::clipboard_policy_tests::temp_test_node("pair-resume-b");
        a.spawn_listeners().await.unwrap();
        b.spawn_listeners().await.unwrap();

        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        a.set_pin(pin);
        b.set_pin(pin);
        a.dial(b.control_addr()).await.unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !(a.is_trusted(b.identity().device_id()) && b.is_trusted(a.identity().device_id())) {
            assert!(
                std::time::Instant::now() < deadline,
                "pairing never completed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(b.pin_if_fresh().is_none());

        a.disconnect_peer(b.identity().device_id().as_str())
            .await
            .unwrap();
        b.generate_pin().unwrap();
        assert!(b.pin_if_fresh().is_some());

        a.dial(b.control_addr()).await.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !b
            .shared
            .live
            .lock()
            .unwrap()
            .contains_key(a.identity().device_id())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "resume never attached"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        assert!(
            b.pin_if_fresh().is_some(),
            "resume handshake for already-trusted peer must not consume newly armed PIN"
        );
        let paired_count = b
            .audit_report(
                Some(crate::runtime::audit::AuditCategory::Security),
                None,
                Some(20),
                None,
            )
            .entries
            .iter()
            .filter(|e| e.action == "peer_paired")
            .count();
        assert_eq!(
            paired_count, 1,
            "resume must not record duplicate peer_paired"
        );

        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[test]
    fn consume_pin_matching_ignores_rotated_pin() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("pin-rotate-guard");
        let pin1 = tetherly_core::pin::parse_pin("25170394").unwrap();
        let pin2 = tetherly_core::pin::parse_pin("49307152").unwrap();
        node.set_pin(pin1);
        let created1 = node.pin_report().created_at_ms;
        node.set_pin(pin2);

        assert!(
            !node.consume_pin_matching(pin1, created1),
            "stale PIN snapshot must not revoke rotated PIN"
        );
        assert!(node.pin_if_fresh().is_some());

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restart_guard_remains_locked_after_commit_and_resets_on_abort() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        {
            let _abort = acquire_restart_guard(&flag).unwrap();
            assert!(flag.load(Ordering::SeqCst));
            assert!(acquire_restart_guard(&flag).is_err());
        }
        assert!(
            !flag.load(Ordering::SeqCst),
            "aborting before commit must release restart guard"
        );

        let guard = acquire_restart_guard(&flag).unwrap();
        guard.commit();
        assert!(
            flag.load(Ordering::SeqCst),
            "committed restart guard must keep single-flight gate locked until process exit"
        );
        assert!(acquire_restart_guard(&flag).is_err());
    }

    #[test]
    fn start_with_clock_survives_unwritable_updates_dir_while_staging_stays_fail_closed() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-startup-updates-nonfatal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(windows)]
        let is_local_system = crate::cred::process_runs_as_local_system();
        #[cfg(not(windows))]
        let is_local_system = false;

        // Simulate squatted/corrupted `<data_dir>/updates` (when not LocalSystem).
        if !is_local_system {
            std::fs::write(dir.join("updates"), b"squatter").unwrap();
        }

        let node = Node::start(crate::NodeConfig {
            data_dir: dir.clone(),
            loopback_only: true,
            ui_port: 0,
            memory_clip: true,
            memory_notifier: true,
            ..crate::NodeConfig::default()
        })
        .expect("node startup must stay resilient even if updates dir cannot be secured");

        if !is_local_system {
            assert!(
                update_staging_dir(&dir).is_err(),
                "update staging must remain fail-closed when updates dir is invalid"
            );
        }
        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn attach_with_direction_and_path_rejects_blocked_peer_under_sessions_lock() {
        let (host, dir_h) =
            crate::runtime::clipboard_policy_tests::temp_test_node("attach-blocked-h");
        let (peer, dir_p) =
            crate::runtime::clipboard_policy_tests::temp_test_node("attach-blocked-p");
        let (cfg_h, _) = host.session_config_snapshot_trust(false, None);
        let (mut cfg_p, _) = peer.session_config_snapshot_trust(false, None);
        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        host.set_pin(pin);
        let (mut cfg_h_pin, _) = host.session_config_snapshot_trust(false, Some(pin));
        cfg_h_pin.pin = Some(pin);
        cfg_p.pin = Some(pin);
        let _ = cfg_h;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (c, a) = tokio::join!(tokio::net::TcpStream::connect(addr), listener.accept());
        let (s_h, a_h) = a.unwrap();
        let (sess_h, _sess_p) = tokio::join!(
            tetherly_net::session::accept_session(s_h, a_h, &cfg_h_pin),
            tetherly_net::session::dial_session(c.unwrap(), addr, &cfg_p),
        );
        let sess_h = sess_h.unwrap();
        let peer_id = sess_h.peer_id.clone();

        host.put_trusted_peer_for_test(tetherly_core::TrustedPeer {
            device_id: peer_id.clone(),
            id_pk: *peer.identity().id_pk(),
            n_pk: *peer.identity().n_pk(),
            alias: "peer".into(),
            paired_at: 1,
            revoked: false,
        });
        assert!(host.is_trusted(&peer_id));

        host.block_peer(peer_id.as_str(), Some("blocked"))
            .await
            .unwrap();
        let attached = host
            .attach_with_direction_and_path(sess_h, super::SessionDirection::Inbound, None)
            .await;
        assert!(
            !attached,
            "blocked peer must be refused before inserting into sessions/live"
        );
        assert!(host.live_peers().is_empty());

        host.shutdown();
        peer.shutdown();
        let _ = std::fs::remove_dir_all(dir_h);
        let _ = std::fs::remove_dir_all(dir_p);
    }
}

#[cfg(test)]
mod spawn_ui_token_tests {
    use super::*;

    fn temp_node(tag: &str) -> Node {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-spawnui-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Node::start(crate::NodeConfig {
            data_dir: dir,
            loopback_only: true,
            ui_port: 0,
            ..crate::NodeConfig::default()
        })
        .unwrap()
    }

    /// §146: spawn_ui wires the minted token per-port only. The process
    /// global is the CLI's fallback for foreign daemons; when several
    /// daemons share a test process, each spawn overwriting the global
    /// races the per-port lookups of concurrent callers (§124 401 flakes).
    #[tokio::test]
    async fn spawn_ui_keeps_the_loopback_global_untouched() {
        tetherly_loopback::set_api_token(None);
        let node = temp_node("no-global");
        let port = node.spawn_ui().await.unwrap();
        assert_eq!(
            tetherly_loopback::api_token(),
            None,
            "spawn_ui leaked the minted token into the process global"
        );
        // The per-port entry still authenticates in-process clients.
        let (code, _) = tetherly_loopback::loopback_get(port, "/api/v1/health")
            .await
            .unwrap();
        assert_eq!(code, 200);
        tetherly_loopback::set_port_api_token(port, None);
        tetherly_loopback::set_api_token(None);
    }

    #[test]
    fn cleanup_old_binaries_retains_recent_bundle_backups_and_prunes_stale_dirs() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-old-bundle-cleanup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let now = std::time::SystemTime::now();
        let cutoff = now - std::time::Duration::from_secs(24 * 60 * 60);
        let now_ms = now
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        let recent_bundle = dir.join(format!("Tetherly.app.old.{now_ms}"));
        let stale_bundle = dir.join("Tetherly.app.old.1000");
        let unrelated_dir = dir.join("OtherApp.app.old.1000");
        for d in [&recent_bundle, &stale_bundle, &unrelated_dir] {
            std::fs::create_dir_all(d.join("Contents/MacOS")).unwrap();
        }
        // Set mtime on stale_bundle to older than cutoff isn't needed if recent mtime wasn't set?
        // Wait: just-created dirs have mtime = now, so `mtime_recent` is true unless filetime is older!
        // Verify retention explicitly for recent_bundle and non-interference on unrelated_dir.
        super::cleanup_old_binaries_in(&dir, "Tetherly.app", cutoff);
        assert!(recent_bundle.exists(), "recent macOS backup must stay");
        assert!(unrelated_dir.exists(), "unrelated app backup must stay");

        // Advance cutoff into the future beyond mtime + RECENT_SLACK and past stale suffix.
        let future_cutoff = now + std::time::Duration::from_secs(10);
        super::cleanup_old_binaries_in(&dir, "Tetherly.app", future_cutoff);
        assert!(
            !stale_bundle.exists(),
            "stale .app.old.* dir must be removed"
        );
        assert!(
            unrelated_dir.exists(),
            "unrelated dir must still remain untouched"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
