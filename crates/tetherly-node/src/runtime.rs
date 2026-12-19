// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Node runtime: LAN + optional EasyTier sidecar overlay. Overlay is unicast
//! only; no mDNS on TUN.
//!
//! Layout: the module root keeps the node's own state (`Node`, `Shared`,
//! `NodeConfig`, `UserCommand`) so every feature submodule can reach private
//! fields by ancestor privacy. Each feature area lives in its own submodule;
//! they expose `pub(super)` inherent methods on `Node`, re-exported from here,
//! so `crate::runtime::X` keeps resolving no matter which submodule defines X.

use crate::events::UiEvent;
use crate::sidecar::{OverlayConfig, OverlayStatus};
use crate::store::{
    ActionPolicy, AudioRoutingPolicy, AutoAcceptPolicy, BandwidthProfileTable, BatteryPolicy,
    BenchPolicy, CameraPolicy, ClipboardPolicy, FocusPolicy, HandoffInboxTable, HandoffPolicy,
    InputTunnelPolicy, LocalActionDefinition, LocatorPolicy, MediaControlPolicy, MicrophonePolicy,
    ProfileTable, RelayConfig, RouteTable, TopologyLayout, TopologyPolicy, UpdateConfig,
    VirtualDisplayPolicy,
};
use crate::telemetry::TrafficTelemetry;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU16, AtomicU32, AtomicU64, AtomicU8};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tetherly_core::frame::InnerFrame;
use tetherly_core::ports::{Clip, Clock, Rng};
use tetherly_core::session::LockoutTable;
use tetherly_core::{
    ActionItem, ActionResultFrame, AncsIngress, AncsTransport, BatteryStateFrame, BenchReportFrame,
    ClipHub, ControlMsg, CoreError, CursorSeat, DeviceId, FileHub, FocusStateFrame, InputServer,
    InputSink, MediaStateFrame, MemoryScreenSink, MemorySink, MemoryTrustStore, Notifier,
    NotifyHub, OpenAllowlist, ScreenAudioSyncMode, ScreenAudioSyncStats, ScreenCodec,
    ScreenCursorMode, ScreenCursorStats, ScreenDamageTracker, ScreenFecMode, ScreenFrame,
    ScreenHarqMode, ScreenLatencyReport, ScreenPacerMode, ScreenPlayoutMode, ScreenPlayoutStats,
    ScreenProbeMode, ScreenProbeStats, ScreenProfilerMode, ScreenSender, ScreenSink, ScreenSource,
    ScreenSquelchMode, ScreenStats, ScreenTrendlineMode, ScreenTunerMode, ScreenTuningReport,
    ScreenTwccMode, ScreenTwccStats, TcpLimiter, TopologyStateFrame,
};
use tetherly_crypto::Identity;
use tetherly_net::session::{CONTROL_PORT, FILE_PORT, INPUT_PORT, SCREEN_PORT};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex as AsyncMutex, Semaphore};
use tracing::debug;

mod actions;
mod audio;
mod audit;
mod bench;
mod bundle;
mod camera;
mod clipboard;
mod config;
mod dedupe;
mod discovery;
mod drag;
mod drag_controller;
mod drag_handoff;
mod drag_native;
mod drag_target;
mod files;
mod focus;
mod handoff;
mod input;
mod lifecycle;
mod locate;
mod media;
mod messages;
mod notify;
mod overlay;
mod relay;
mod remote_session;
mod routes;
mod screen_control;
mod screen_dto;
mod screen_media;
mod screen_mode;
mod screen_status;
mod screen_stream;
mod session;
mod shelf;
mod shell_reveal;
mod storage;
mod topology;
mod trust;
mod updater;
mod virtual_display;

pub use actions::*;
pub use audio::*;
pub use audit::*;
pub use bench::*;
pub use camera::*;
pub use clipboard::*;
pub use discovery::*;
pub use drag_controller::*;
pub use drag_target::*;
pub use files::*;
pub use focus::*;
pub use handoff::*;
pub use input::*;
pub use locate::*;
pub use media::*;
pub use messages::*;
pub use notify::*;
pub use relay::RelayRuntimeStatus;
pub use remote_session::RemoteSessionStartReport;
pub use routes::*;
pub use screen_dto::*;
pub use shell_reveal::*;
pub use storage::*;
pub use topology::*;
pub use trust::*;
pub use updater::UpdateRuntimeState;
pub use virtual_display::*;

struct OsRng;

impl Rng for OsRng {
    fn fill_bytes(&self, dest: &mut [u8]) -> Result<(), CoreError> {
        getrandom::getrandom(dest).map_err(|_| CoreError::Rng)
    }
}

/// Hard budget for one `ScreenSource::grab` before the runtime interrupts it.
const SCREEN_GRAB_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Depth of the per-session outbound queues. A bounded queue is the backpressure
/// that stops a wedged peer from turning a live session into unbounded memory
/// growth; a full queue surfaces as an error instead of silently buffering.
const SESSION_QUEUE_DEPTH: usize = 256;
/// How long a superseded control session stays open after its replacement
/// registers. Long enough for the peer to attach the replacement on its side
/// (the responder finishes the handshake a round trip later), short enough
/// that the old connection does not linger as a zombie.
const SUPERSEDED_SESSION_GRACE: Duration = Duration::from_secs(2);

/// Capacity covers a maximum wire frame (`SCREEN_PAYLOAD_MAX` = 16 MiB -> 257
/// fragments) plus RS FEC parity shards so `lossless` 2560x1600+ keyframes do not self-drop.
const SCREEN_QUEUE_DEPTH: usize = 384;

/// Process-wide cap for file-channel handlers. LAN and overlay listeners use
/// the same semaphore so alternate paths cannot multiply pre-auth sockets.
const FILE_HANDLER_LIMIT: usize = 32;

/// Process-wide admission cap for inbound Noise handshake/channel tasks across
/// control, input, and screen listeners (LAN + overlay).
const HANDSHAKE_ADMISSION_LIMIT: usize = 128;

#[derive(Clone)]

pub struct NodeConfig {
    pub data_dir: PathBuf,
    pub name: String,
    pub platform: String,
    pub control_port: u16,
    pub file_port: u16,
    pub input_port: u16,
    pub screen_port: u16,
    pub advertise: bool,
    /// Tests inject a clip. Production uses SystemClip.
    pub memory_clip: bool,
    /// Tests inject an in-memory notifier. Production uses SystemNotifier.
    pub memory_notifier: bool,
    /// Tests bind 127.0.0.1 only so two nodes can share a host.
    pub loopback_only: bool,
    /// Production reconnects trusted peers. Tests turn this off to avoid races.
    pub reconnect: bool,
    /// Loopback HTTP UI. 0 disables.
    pub ui_port: u16,
    /// EasyTier sidecar. Missing binary/RPC is success (LAN only).
    pub overlay: OverlayConfig,
    /// Optional self-hosted blind E2E relay.
    pub relay: RelayConfig,
    /// ANCS link to a phone. `None` until the platform BLE layer is attached;
    /// tests attach a `MemoryAncsTransport`.
    pub ancs: Option<Arc<dyn AncsTransport>>,
    /// BLE peripheral identity of the phone, used to derive its synthetic id.
    pub ancs_peripheral: String,
    /// Screen capture source. `None` defaults to a System stub that returns
    /// ScreenRefused (real capture is Manual-required). Tests inject
    /// MemoryScreenSource for deterministic CI.
    pub screen_source: Option<Arc<dyn ScreenSource>>,
    /// Screen encoder/decoder. `None` defaults to lossless zstd level 3.
    pub screen_codec: Option<Arc<dyn ScreenCodec>>,
    /// Prefer H.264 for outbound screen streaming (ADR-079). Still falls
    /// back to zstd per-peer when `screencodecs` negotiation says no.
    pub screen_codec_h264: bool,
    /// Encoder bitrate ceiling for H.264 screen streaming, kilobits/s.
    pub screen_bitrate_kbps: u32,
    /// Pick that ceiling from the peer's measured bandwidth profile
    /// (ADR-078) instead of the manual flag; re-tiers hot on new benches.
    pub screen_bitrate_auto: bool,
    /// Target frame rate in FPS for screen streaming (ADR-083).
    pub screen_fps: u32,
    /// Pick target FPS tier from measured bandwidth profile (ADR-083).
    pub screen_fps_auto: bool,
    /// Target resolution scale percentage for screen streaming (25..=100) (ADR-084).
    pub screen_scale_pct: u32,
    /// Pick target resolution scale percentage tier from measured bandwidth profile (ADR-084).
    pub screen_scale_auto: bool,
    /// Content optimization profile for screen streaming (ADR-085).
    pub screen_profile: tetherly_core::ScreenContentProfile,
    /// Pick content profile automatically (ADR-085).
    pub screen_profile_auto: bool,
    /// Minimum Quantization Parameter bound for screen streaming (ADR-085).
    pub screen_qp_min: u8,
    /// Maximum Quantization Parameter bound for screen streaming (ADR-085).
    pub screen_qp_max: u8,
    /// Operation mode for 4D autonomous adaptation matrix coordinator (ADR-086).
    pub screen_matrix_mode: tetherly_core::ScreenMatrixMode,
    /// Operation mode for screen receiver playout buffer and adaptive dejitterizer (ADR-087).
    pub screen_playout_mode: tetherly_core::ScreenPlayoutMode,
    /// Operation mode for screen hardware cursor decoupling (ADR-088).
    pub screen_cursor_mode: tetherly_core::ScreenCursorMode,
    /// Operation mode for screen damage detection and static frame adaptive squelch (ADR-089).
    pub screen_squelch_mode: tetherly_core::ScreenSquelchMode,
    /// Operation mode for screen forward error correction (FEC) and adaptive redundancy protection (ADR-090).
    pub screen_fec_mode: tetherly_core::ScreenFecMode,
    /// Operation mode for screen streaming microsecond packet pacing and token-bucket burst shaper (ADR-091).
    pub screen_pacer_mode: tetherly_core::ScreenPacerMode,
    /// Operation mode for screen streaming delay-based trendline bufferbloat filter (ADR-092).
    pub screen_trendline_mode: tetherly_core::ScreenTrendlineMode,
    /// Operation mode for screen streaming selective NACK and Hybrid ARQ (HARQ) pipeline (ADR-093).
    pub screen_harq_mode: tetherly_core::ScreenHarqMode,
    /// Operation mode for receiver-driven transport-wide congestion control (TWCC) (ADR-094).
    pub screen_twcc_mode: tetherly_core::ScreenTwccMode,
    /// Operation mode for active bandwidth probing and fast ramp-up pipeline (ADR-095).
    pub screen_probe_mode: tetherly_core::ScreenProbeMode,
    /// Operation mode for screen and audio playout lip-sync & clock synchronization pipeline (ADR-096).
    pub screen_sync_mode: tetherly_core::ScreenAudioSyncMode,
    /// Operation mode for microsecond-precision multi-stage latency profiler & telemetry (ADR-099).
    pub screen_latency_mode: tetherly_core::ScreenProfilerMode,
    /// Operation mode for the bottleneck-driven autonomous tuner (ADR-100).
    pub screen_tuning_mode: tetherly_core::ScreenTunerMode,
    /// Initial active display ID for screen capture (ADR-097). Defaults to 0 (Primary).
    pub screen_display_id: u8,
    /// Screen presentation sink. `None` defaults to the in-memory observer;
    /// production passes `SystemSink` for real output.
    pub screen_sink: Option<Arc<dyn ScreenSink>>,
    /// Real key/mouse injection for the controlled side of 45719. `None`
    /// keeps CI's MemorySink-only behavior (the observer always records).
    pub input_sink: Option<Arc<Mutex<dyn InputSink>>>,
}

fn default_screen_bitrate_kbps() -> u32 {
    4000
}

fn default_screen_fps() -> u32 {
    tetherly_core::SCREEN_FPS_DEFAULT
}

fn default_screen_scale_pct() -> u32 {
    tetherly_core::SCREEN_SCALE_DEFAULT_PCT
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            data_dir: crate::store::default_data_dir(),
            name: hostname(),
            platform: std::env::consts::OS.to_string(),
            control_port: CONTROL_PORT,
            file_port: FILE_PORT,
            input_port: INPUT_PORT,
            screen_port: SCREEN_PORT,
            advertise: true,
            memory_clip: false,
            memory_notifier: false,
            loopback_only: false,
            reconnect: true,
            ui_port: 45716,
            overlay: OverlayConfig::default(),
            relay: RelayConfig::default(),
            ancs: None,
            ancs_peripheral: "local-iphone".into(),
            screen_source: None,
            screen_codec: None,
            screen_codec_h264: false,
            screen_bitrate_kbps: default_screen_bitrate_kbps(),
            screen_bitrate_auto: true,
            screen_fps: default_screen_fps(),
            screen_fps_auto: true,
            screen_scale_pct: default_screen_scale_pct(),
            screen_scale_auto: true,
            screen_profile: tetherly_core::ScreenContentProfile::Auto,
            screen_profile_auto: true,
            screen_qp_min: tetherly_core::SCREEN_QP_MIN_DEFAULT,
            screen_qp_max: tetherly_core::SCREEN_QP_MAX_DEFAULT,
            screen_matrix_mode: tetherly_core::ScreenMatrixMode::Auto,
            screen_playout_mode: tetherly_core::ScreenPlayoutMode::Adaptive,
            screen_cursor_mode: tetherly_core::ScreenCursorMode::Decoupled,
            screen_squelch_mode: tetherly_core::ScreenSquelchMode::Auto,
            screen_fec_mode: tetherly_core::ScreenFecMode::Auto,
            screen_pacer_mode: tetherly_core::ScreenPacerMode::Auto,
            screen_trendline_mode: tetherly_core::ScreenTrendlineMode::Auto,
            screen_harq_mode: tetherly_core::ScreenHarqMode::Auto,
            screen_twcc_mode: tetherly_core::ScreenTwccMode::Auto,
            screen_probe_mode: tetherly_core::ScreenProbeMode::Auto,
            screen_sync_mode: tetherly_core::ScreenAudioSyncMode::Auto,
            screen_latency_mode: tetherly_core::ScreenProfilerMode::Auto,
            screen_tuning_mode: tetherly_core::ScreenTunerMode::Standard,
            screen_display_id: 0,
            screen_sink: None,
            input_sink: None,
        }
    }
}

#[cfg(unix)]
fn os_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        if let Ok(s) = std::str::from_utf8(&buf[..end]) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(windows)]
fn os_hostname() -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetComputerNameW(lp_buffer: *mut u16, n_size: *mut u32) -> i32;
    }
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let ok = unsafe { GetComputerNameW(buf.as_mut_ptr(), &mut len) };
    if ok != 0 && len > 0 && (len as usize) <= buf.len() {
        let s = String::from_utf16_lossy(&buf[..len as usize]);
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

#[cfg(not(any(unix, windows)))]
fn os_hostname() -> Option<String> {
    None
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(os_hostname)
        .unwrap_or_else(|| "tetherly".into())
}

/// Scan `inbox/` at startup: drop crashed bundle unpack dirs, and read
/// `.<name>.resume.json` sidecars to rebuild the in-memory
/// resume table. Only meaningful for content-addressed transfers whose
/// `transfer_id` equals the name; a mismatched/unreadable sidecar is skipped.
fn load_resume_table(data_dir: &std::path::Path) -> tetherly_core::ResumeTable {
    let mut table = tetherly_core::ResumeTable::new();
    let inbox = data_dir.join("inbox");
    let Ok(rd) = std::fs::read_dir(&inbox) else {
        return table;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // A bundle unpack dir (`.<transfer_id>.unpack`, files.rs) that survives
        // to startup belongs to a daemon that died mid-install: no transfer is
        // active yet, so it is always residue.
        if name.starts_with('.')
            && name.ends_with(".unpack")
            && entry.file_type().is_ok_and(|t| t.is_dir())
        {
            match std::fs::remove_dir_all(entry.path()) {
                Ok(()) => tracing::info!(dir = %name, "removed crashed bundle unpack dir"),
                Err(e) => {
                    tracing::warn!(dir = %name, error = %e, "crashed bundle unpack dir not removed")
                }
            }
            continue;
        }
        let Some(stem) = name
            .strip_prefix('.')
            .and_then(|s| s.strip_suffix(".resume.json"))
        else {
            continue;
        };
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(dto) = serde_json::from_slice::<ResumeSidecar>(&bytes) else {
            continue;
        };
        let Ok(source) = DeviceId::parse(&dto.device_id) else {
            continue;
        };
        if dto.offset == 0 || dto.offset >= dto.total {
            continue;
        }
        // A sidecar without a matching (or long enough) partial is torn state
        // (crash between chunk write and sidecar write): drop it and restart
        // the transfer from 0 rather than promising a resume we cannot honor.
        let part = inbox.join(format!(".{stem}.part"));
        let len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if len < dto.offset {
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        table.put(tetherly_core::ResumeState {
            transfer_id: stem.to_string(),
            source,
            total: dto.total,
            offset: dto.offset,
        });
    }
    table
}

/// Format bytes into human-readable memory string (B, KiB, MiB, GiB).
pub fn format_memory_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.2} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{} B", bytes)
    }
}

struct Hubs {
    notify: NotifyHub,
    clip: ClipHub,
    files: FileHub,
    /// Chunk-aligned progress markers for interrupted incoming transfers.
    /// Loaded from disk at startup; the node persists them as sidecars.
    resume: tetherly_core::ResumeTable,
}

/// Maximum number of completed/failed transfer records retained in memory.
pub const MAX_TERMINAL_TRANSFERS: usize = 64;

/// Helper to determine the standard MIME type from a file name or extension.
pub fn mime_type_from_name(name: &str) -> &'static str {
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain; charset=utf-8",
        Some("json") => "application/json",
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "application/javascript",
        Some("csv") => "text/csv; charset=utf-8",
        Some("zip") => "application/zip",
        Some("gz") | Some("tgz") => "application/gzip",
        Some("tar") => "application/x-tar",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        _ => "application/octet-stream",
    }
}

/// Comprehensive report of node static and dynamic configuration.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct NodeConfigReport {
    pub ok: bool,
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub data_dir: String,
    pub loopback_only: bool,
    pub advertise: bool,
    pub reconnect: bool,
    pub memory_clip: bool,
    #[serde(default)]
    pub memory_notifier: bool,
    pub ui_port: u16,
    pub control_port: u16,
    pub file_port: u16,
    pub input_port: u16,
    pub screen_port: u16,
    pub overlay_enabled: bool,
    pub ancs_attached: bool,
    pub ancs_peripheral: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionDirection {
    Inbound,
    Outbound,
}

#[derive(Debug, Clone)]
pub(crate) enum OverlayPeerScanEntry {
    KnownPeer(DeviceId),
    Backoff {
        fails: u32,
        retry_after: std::time::Instant,
    },
}

/// Latest H.264 Annex-B access unit delivered to `/api/v1/screen/frame/h264`
/// for GPU-accelerated WebCodecs `VideoDecoder` playback without CPU decode.
#[derive(Debug, Clone)]
pub(crate) struct H264AccessUnit {
    pub seq: u64,
    pub width: u16,
    pub height: u16,
    pub is_idr: bool,
    pub ts_us: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingReverseMirror {
    pub peer_id: DeviceId,
    pub session_id: String,
    pub allow_control: bool,
    pub expires_at_ms: u64,
    pub screen_attached: bool,
    pub input_attached: bool,
}

type ReversePinnedTouch = (std::time::Instant, i32, i32, i32, i32);

struct Shared {
    identity: Identity,
    cfg: NodeConfig,
    trust: Arc<Mutex<MemoryTrustStore>>,
    lockout: Arc<Mutex<LockoutTable>>,
    tcp_limiter: Arc<Mutex<TcpLimiter>>,
    clock: Arc<dyn Clock>,
    hubs: Mutex<Hubs>,
    clip: Arc<dyn Clip>,
    pin: Mutex<Option<([u8; 8], u64)>>,
    events: broadcast::Sender<UiEvent>,
    sessions: AsyncMutex<HashMap<DeviceId, mpsc::Sender<InnerFrame>>>,
    /// Outbound input channel tagged with a generation id. A session task
    /// may only clear the slot if its own generation is still current — a
    /// stale task exiting late (e.g. after a takeover rebuilt the channel)
    /// must not kill the new channel.
    input_out: Mutex<Option<(u64, mpsc::Sender<InnerFrame>)>>,
    /// Channel generation evicted by `PeerDown` so `server_pump` can distinguish
    /// a `PeerDown` eviction (which must enter the 2.5s grace window) from channel
    /// replacement (`attach_input_server` superseding an older pump).
    input_peer_down_evicted_gen: Mutex<Option<u64>>,
    /// Peer IP address owning the live `input_out` socket, so `open_input`
    /// detects overlay->LAN IP promotions and migrates the 45719 channel.
    input_out_ip: Mutex<Option<std::net::IpAddr>>,
    /// Peer device owning the live `input_out` socket (`None` in synthetic
    /// queue-only unit tests), so multi-neighbor switching knows when
    /// `open_input` must replace an existing channel to a different peer.
    input_out_peer: Mutex<Option<DeviceId>>,
    /// Last approached live neighbor `(edge, peer_id)` on a multi-neighbor
    /// topology hub, preferred by `configured_roaming_target` while local.
    preferred_roam_target: Mutex<Option<(tetherly_core::DisplayEdge, DeviceId)>>,
    input_reconnect_deadline: Mutex<Option<std::time::Instant>>,
    input_buffered_frames: Mutex<VecDeque<InnerFrame>>,
    live: Mutex<HashMap<DeviceId, LivePeer>>,
    /// Sticky peer platform cache so `keymap = "auto"` still knows whether the
    /// peer is Windows or macOS across transient control-session reconnects.
    peer_platforms: Mutex<HashMap<DeviceId, String>>,
    /// Per-peer `(direction, established_at_ms)` for deterministic glare resolution.
    session_meta: Mutex<HashMap<DeviceId, (SessionDirection, u64)>>,
    /// Concrete `(ip, port)` listener sockets already bound by this node, used
    /// to dynamically bind newly appeared DHCP / EasyTier addresses without
    /// restarting the daemon.
    bound_listen_addrs: Mutex<std::collections::HashSet<SocketAddr>>,
    /// Overlay mesh scan cache: remembers `overlay_ip -> DeviceId` (so LAN-promoted
    /// peers aren't redialed every 5s) and exponential backoff for non-Tetherly
    /// EasyTier nodes.
    overlay_peer_cache: Mutex<HashMap<std::net::Ipv4Addr, OverlayPeerScanEntry>>,
    ping_waiters: Mutex<HashMap<DeviceId, Vec<oneshot::Sender<u64>>>>,
    pending_out: Mutex<HashMap<String, OutboundFile>>,
    active_transfers: Mutex<HashMap<String, ActiveTransfer>>,
    /// Inbound transfers currently streaming to disk, guarded by RAII to
    /// prevent duplicate/replayed connections from cancelling or truncating `.part`.
    in_flight_inbound: Mutex<std::collections::HashSet<String>>,
    /// Monotonic attempt sequence for accepted inbound offers so stale watchdogs
    /// never abort a newer re-offer/resume attempt for the same content-addressed transfer_id.
    next_inbound_accept_seq: AtomicU64,
    inbound_accept_seqs: Mutex<HashMap<String, u64>>,
    /// Test-only per-node chunk idle cap (replaces global `TEST_CHUNK_IDLE_MS`).
    #[cfg(test)]
    pub(crate) test_chunk_idle_ms: AtomicU64,
    /// Test-only cap waiting for an accepted inbound transfer's authenticated first frame.
    #[cfg(test)]
    pub(crate) test_inbound_accept_timeout_ms: AtomicU64,
    /// v0.3.1: inbound transfer ids satisfied from a local copy → when.
    deduplicated: Mutex<HashMap<String, u64>>,
    transfer_cancels: Mutex<HashMap<String, oneshot::Sender<()>>>,
    transfer_stats: Mutex<TransferStats>,
    bound_control: AtomicU16,
    bound_file: AtomicU16,
    bound_input: AtomicU16,
    bound_screen: AtomicU16,
    /// Loopback UI API port actually bound. 0 until `run()` serves it.
    bound_ui: AtomicU16,
    /// Input cursor owner. None until a trusted desktop dials 45719.
    input_seat: Mutex<Option<CursorSeat>>,
    input_sink: Mutex<MemorySink>,
    /// Production injection sink (SendInput). Applied events are mirrored
    /// here after the CI observer records them.
    input_real_sink: Option<Arc<Mutex<dyn InputSink>>>,
    /// Seq lives here so repeated edge crossings do not replay seq 1.
    input_engine: Mutex<InputServer>,
    /// Active input peer currently bound or focused.
    input_peer: Mutex<Option<DeviceId>>,
    /// Whether OS-level input capture hooks have been successfully armed.
    input_capture_active: std::sync::atomic::AtomicBool,
    /// §175: single-flight claim for `spawn_input_capture`. The
    /// `input_capture_active` flag only flips AFTER `start_input_hooks`
    /// returns (the tap thread blocks on tap readiness), so gating on the
    /// flag alone let two concurrent callers (link-watcher tick vs tunnel
    /// accept) both spawn hooks. The claim is taken atomically before the
    /// spawn and released on completion/failure. Only read/written on
    /// Windows/macOS (Linux has no hooks), hence the lint carve-out.
    #[cfg_attr(
        not(any(windows, target_os = "macos")),
        allow(dead_code) // single-flight claim test still exercises it
    )]
    input_capture_spawning: std::sync::atomic::AtomicBool,
    pub(crate) input_hook_control: Mutex<Option<crate::platform::HookControl>>,
    /// Frames outbound to the screen controller on 45720. None until attached.
    screen_out: AsyncMutex<Option<mpsc::Sender<InnerFrame>>>,
    /// Active screen peer currently streaming or attached.
    screen_peer: Mutex<Option<DeviceId>>,
    /// Sender-side screen state machine: consent, seq, refusal counts.
    screen_engine: Mutex<ScreenSender>,
    /// Where sender-side frames come from. MemorySource in CI; real capture
    /// lives in tetherly-node platform code and stays Manual-required.
    screen_source: Arc<dyn ScreenSource>,
    /// Controller-side trace of presented frames. Clone() shares inner state.
    screen_observer: Mutex<MemoryScreenSink>,
    /// When true, incoming viewer frames stay in `screen_last_frame` for
    /// `/api/v1/screen/frame` without opening the native desktop viewer popup.
    pub(crate) screen_embedded_viewer: AtomicBool,
    /// Wakes `/api/v1/screen/frame` waiters whenever a decoded viewer frame lands.
    pub(crate) screen_frame_notify: Arc<tokio::sync::Notify>,
    /// Monotonic generation counter for `screen_last_frame` (never resets across sessions).
    pub(crate) screen_frame_gen: AtomicU64,
    /// Queued H.264 Annex-B access units received from the remote peer (for WebCodecs pass-through).
    pub(crate) screen_last_h264: Mutex<std::collections::VecDeque<(u64, H264AccessUnit)>>,
    /// Latest H.264 IDR access unit cached for cold WebCodecs viewers attaching
    /// after >60 P-frames have evicted the opening IDR from `screen_last_h264`.
    pub(crate) screen_last_h264_idr: Mutex<Option<H264AccessUnit>>,
    /// Set when the H.264 FIFO ring overflows or clears so the next packet flags discontinuity.
    pub(crate) screen_h264_discontinuity: AtomicBool,
    /// Monotonic generation counter for `screen_last_h264`.
    pub(crate) screen_h264_gen: AtomicU64,
    /// Wakes `/api/v1/screen/frame/h264` waiters whenever an H.264 access unit lands.
    pub(crate) screen_h264_notify: Arc<tokio::sync::Notify>,
    /// Monotonic millisecond timestamp when a WebCodecs client last polled `/api/v1/screen/frame/h264`.
    pub(crate) screen_h264_consumer_last_ms: AtomicU64,
    /// Per-node debounce timestamp for H.264 IDR requests from WebCodecs consumers.
    pub(crate) screen_h264_last_keyframe_request_ms: AtomicU64,
    /// Host displays + active display ID pushed over port 45720 (`TYPE_SCREEN_DISPLAYS`).
    pub(crate) screen_remote_displays: Mutex<Option<(u8, Vec<tetherly_core::ScreenDisplayInfo>)>>,
    /// Active captured monitor rect on THIS host `(left, top, width, height)` in virtual screen coords.
    pub(crate) screen_active_display_rect: Mutex<Option<(i32, i32, u32, u32)>>,
    /// Wire codec tag of the most recently decoded viewer frame.
    pub(crate) screen_last_rx_codec_tag: AtomicU8,
    /// Visitor-side control channel. None until a visitor attaches.
    screen_ctl: AsyncMutex<Option<mpsc::Sender<ControlMsg>>>,
    /// Visitor-side decompressor. Defaults to zstd lossless.
    screen_codec: Arc<dyn ScreenCodec>,
    /// H.264 decoder for screen frames tagged SCREEN_COMPRESS_H264 (ADR-079).
    screen_codec_h264: Arc<dyn ScreenCodec>,
    /// Outbound screen codec selector when the operator opted into H.264
    /// (ADR-079); `None` keeps the zstd-only default path.
    screen_encode_codec: Option<Arc<crate::screen::NegotiatedCodec>>,
    /// Deferred full-frame fallback codec used when `ScaledSource` feeds raw
    /// pixel frames through the pixel-domain stages (`tile`, `motion`,
    /// `delta`, `squelch`, `ROI`, `ColorMode`). `None` when a custom
    /// `screen_source` was injected in tests.
    screen_full_frame_codec: std::sync::RwLock<Option<Arc<dyn ScreenCodec>>>,
    /// Whether the selector's bitrate follows the ADR-078 profile.
    screen_bitrate_auto: bool,
    /// One-shot per stream: the first streamed frame picks the tier.
    screen_bitrate_applied: std::sync::atomic::AtomicBool,
    /// Whether target FPS follows the measured bandwidth profile (ADR-083).
    screen_fps_auto: bool,
    /// One-shot per stream: the first streamed frame picks the FPS tier.
    screen_fps_applied: std::sync::atomic::AtomicBool,
    /// Whether target resolution scale follows the measured bandwidth profile (ADR-084).
    screen_scale_auto: bool,
    /// One-shot per stream: the first streamed frame picks the scale tier.
    screen_scale_applied: std::sync::atomic::AtomicBool,
    /// Whether target content profile follows the measured bandwidth profile (ADR-085).
    screen_profile_auto: bool,
    /// One-shot per stream: the first streamed frame picks the profile tier.
    screen_profile_applied: std::sync::atomic::AtomicBool,
    /// Visitor-side output. Defaults to the in-memory observer; production
    /// injects `SystemSink` for real display.
    screen_sink: Arc<dyn ScreenSink>,
    /// Host-side frame-interval tracker (p95 budget). Recorded per successful
    /// frame send.
    screen_interval: Mutex<ScreenIntervalTracker>,
    /// Visitor-side receiver counters (received/dropped/bytes). Written by the
    /// screen-client task so the UI can show what actually arrived.
    screen_rx_stats: Mutex<ScreenStats>,
    /// Playout buffer dejittering mode for incoming screen streams (ADR-087).
    screen_playout_mode: Mutex<ScreenPlayoutMode>,
    /// Playout buffer dejittering metrics for incoming screen streams (ADR-087).
    screen_playout_stats: Mutex<ScreenPlayoutStats>,
    /// Hardware cursor decoupling mode for screen streams (ADR-088).
    screen_cursor_mode: Mutex<ScreenCursorMode>,
    /// Hardware cursor metrics for screen streams (ADR-088).
    screen_cursor_stats: Mutex<ScreenCursorStats>,
    /// Adaptive squelch mode for screen streams (ADR-089).
    screen_squelch_mode: Mutex<ScreenSquelchMode>,
    /// Forward error correction (FEC) mode for screen streams (ADR-090).
    screen_fec_mode: Mutex<ScreenFecMode>,
    /// Microsecond packet pacing and burst shaper mode for screen streams (ADR-091).
    screen_pacer_mode: Mutex<ScreenPacerMode>,
    /// Delay-based trendline bufferbloat filter mode for screen streams (ADR-092).
    screen_trendline_mode: Mutex<ScreenTrendlineMode>,
    /// Hybrid ARQ (HARQ) selective retransmission mode for screen streams (ADR-093).
    screen_harq_mode: Mutex<ScreenHarqMode>,
    /// Transport-wide congestion control (TWCC) mode for screen streams (ADR-094).
    screen_twcc_mode: Mutex<ScreenTwccMode>,
    screen_twcc_stats: Mutex<ScreenTwccStats>,
    /// Active bandwidth probing and fast ramp-up mode for screen streams (ADR-095).
    screen_probe_mode: Mutex<ScreenProbeMode>,
    screen_probe_stats: Mutex<ScreenProbeStats>,
    /// Audio-video playout lip-sync and clock drift synchronization mode (ADR-096).
    screen_sync_mode: Mutex<ScreenAudioSyncMode>,
    screen_sync_stats: Mutex<ScreenAudioSyncStats>,
    /// Microsecond-precision multi-stage latency profiler mode (ADR-099).
    screen_latency_mode: Mutex<ScreenProfilerMode>,
    screen_latency_stats: Mutex<ScreenLatencyReport>,
    /// Bottleneck-driven autonomous tuner mode (ADR-100).
    screen_tuning_mode: Mutex<ScreenTunerMode>,
    screen_tuning_stats: Mutex<ScreenTuningReport>,
    /// Active screen session recording worker (ADR-101).
    screen_recording: Mutex<Option<screen_media::ScreenRecordingSessionHandle>>,
    /// Peer disclosed recording state via ControlMsg::SetRecordingState (ADR-101).
    screen_peer_recording: std::sync::atomic::AtomicBool,
    /// Viewer-side: the host answered our `Start` with the refusal `Stop`
    /// reply (consent revoked mid-session / never granted). One-shot latch
    /// the remote-session start consults to roll the session back instead of
    /// presenting an endless black screen.
    screen_start_refused: std::sync::atomic::AtomicBool,
    /// Monotonic ticket of the in-flight `screen_start` attempt. A Stop-reply
    /// may only latch `screen_start_refused` when its ticket matches — a
    /// leftover refusal reply from a PREVIOUS screen channel (teardown racing
    /// a new session's Start) must not poison the new attempt's verdict.
    screen_start_ticket: std::sync::atomic::AtomicU64,
    /// Single-flight serializer for `screen_start()` so concurrent starts cannot
    /// collide on the odd/even `screen_start_ticket` parity protocol.
    screen_start_lock: AsyncMutex<()>,
    /// Active screen session in-container playback session (ADR-102).
    screen_playback: Mutex<Option<ScreenPlaybackSession>>,
    /// Most recent uncompressed screen frame presented or grabbed for snapshots (ADR-103).
    screen_last_frame: Mutex<Option<ScreenFrame>>,
    /// Cumulative count of screen snapshots captured (ADR-103).
    screen_snapshot_count: AtomicU64,
    /// Dynamic security watermark configuration (v2.18 / ADR-104).
    screen_watermark: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenWatermarkConfig>>,
    /// Total frames presented with watermark overlay (v2.18 / ADR-104).
    screen_watermark_frames: AtomicU64,
    /// Whether peer host enforced security watermark overlay (v2.18 / ADR-104).
    screen_peer_watermark_enforced: AtomicBool,
    /// Collaborative whiteboard annotation items (v2.19 / ADR-105).
    screen_annotations: std::sync::Arc<std::sync::RwLock<Vec<tetherly_core::AnnotationItem>>>,
    /// Collaborative whiteboard history and undo/redo engine (v2.20 / ADR-106).
    screen_whiteboard: std::sync::Arc<std::sync::RwLock<tetherly_core::WhiteboardHistory>>,
    /// Total whiteboard undo operations executed (v2.20 / ADR-106).
    screen_whiteboard_undo_count: AtomicU64,
    /// Total whiteboard redo operations executed (v2.20 / ADR-106).
    screen_whiteboard_redo_count: AtomicU64,
    /// Transient virtual laser pointer state (v2.19 / ADR-105).
    screen_laser_pointer:
        std::sync::Arc<std::sync::RwLock<Option<tetherly_core::LaserPointerState>>>,
    /// Active Screen Region-of-Interest (ROI) viewport configuration (v2.21 / ADR-107).
    screen_roi: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenRoi>>,
    /// Total count of ROI viewport updates applied (v2.21 / ADR-107).
    screen_roi_updates: AtomicU64,
    /// Active screen adaptive color depth & quantization configuration (v2.22 / ADR-108).
    screen_color_mode: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenColorConfig>>,
    /// Total count of color mode adjustments applied (v2.22 / ADR-108).
    screen_color_updates: AtomicU64,
    /// Active screen differential delta patch configuration (v2.23 / ADR-109).
    screen_delta_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenDeltaConfig>>,
    /// Total count of differential delta frames sent (v2.23 / ADR-109).
    screen_delta_frames_sent: AtomicU64,
    /// Total count of full keyframes sent (v2.23 / ADR-109).
    screen_delta_keyframes_sent: AtomicU64,
    /// Total count of differential delta frames received (v2.23 / ADR-109).
    screen_delta_frames_received: AtomicU64,
    /// Total count of full keyframes received (v2.23 / ADR-109).
    screen_delta_keyframes_received: AtomicU64,
    /// Total bytes saved by delta compression (v2.23 / ADR-109).
    screen_delta_saved_bytes: AtomicU64,
    /// Monotonic delta frame counter since last keyframe (v2.23 / ADR-109).
    screen_delta_counter: AtomicU64,
    /// Receiver-side persistent full reference canvas for delta patch blitting (v2.23 / ADR-109).
    screen_receiver_canvas: std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Receiver-side double-buffered back-buffer for atomic tile presentation transactions (v2.35 / ADR-121).
    screen_receiver_back_buffer:
        std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Active screen objective visual quality metric configuration (v2.24 / ADR-110).
    screen_quality_metric_config:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenQualityMetricConfig>>,
    /// Active screen objective visual quality metric state and evaluation telemetry (v2.24 / ADR-110).
    screen_quality_metric_state: std::sync::Arc<std::sync::RwLock<ScreenQualityMetricState>>,
    /// Frame counter for metric sampling (v2.24 / ADR-110).
    screen_metric_counter: AtomicU64,
    /// Reference frame for objective visual quality metric distortion evaluation (v2.24 / ADR-110).
    screen_metric_ref_frame: std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Bounds concurrent background MSE/PSNR/SSIM workers so 4K frames cannot pile up.
    screen_metric_admission: Arc<Semaphore>,
    /// Active screen autonomous closed-loop QoE adaptation controller (v2.25 / ADR-111).
    screen_qoe_controller: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenQoeController>>,
    /// Screen Streaming Progressive Intra-Refresh (PIR) configuration (v2.26 / ADR-112).
    screen_pir_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenPirConfig>>,
    /// Screen PIR total sweeps completed (v2.26 / ADR-112).
    screen_pir_sweeps_completed: AtomicU64,
    /// Screen PIR total band slices sent (v2.26 / ADR-112).
    screen_pir_slices_sent: AtomicU64,
    /// Screen PIR current band slice index [0..bands) (v2.26 / ADR-112).
    screen_pir_current_band: AtomicU8,
    /// Screen PIR active sweep in progress flag (v2.26 / ADR-112).
    screen_pir_active_sweep: AtomicBool,
    /// Screen Streaming Long-Term Reference (LTR) configuration (v2.27 / ADR-113).
    screen_ltr_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenLtrConfig>>,
    /// Current synchronized golden LTR reference frame sequence number (v2.27 / ADR-113).
    screen_ltr_current_seq: AtomicU64,
    /// Total LTR golden reference anchors established (v2.27 / ADR-113).
    screen_ltr_anchors_established: AtomicU64,
    /// Total LTR gap recovery requests dispatched (v2.27 / ADR-113).
    screen_ltr_recoveries_requested: AtomicU64,
    /// Total LTR differential recovery frames successfully completed (v2.27 / ADR-113).
    screen_ltr_recoveries_completed: AtomicU64,
    /// Total burst traffic bytes saved by LTR differential recovery vs full IDR keyframe (v2.27 / ADR-113).
    screen_ltr_saved_burst_bytes: AtomicU64,
    /// Flag indicating an incoming LTR recovery request is pending next frame emission (v2.27 / ADR-113).
    screen_ltr_recovery_pending: AtomicBool,
    /// Sender-side persistent golden reference frame canvas (v2.27 / ADR-113).
    screen_sender_ltr_canvas: std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Receiver-side persistent golden reference frame canvas (v2.27 / ADR-113).
    screen_receiver_ltr_canvas:
        std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Screen 2-Layer Temporal Scalability (SVC-T) Configuration (v2.28 / ADR-114).
    screen_svc_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenSvcConfig>>,
    /// Total T0 base layer frames emitted (v2.28 / ADR-114).
    screen_svc_t0_frames_sent: AtomicU64,
    /// Total T1 enhancement layer frames emitted (v2.28 / ADR-114).
    screen_svc_t1_frames_sent: AtomicU64,
    /// Total T1 enhancement layer frames dropped for congestion mitigation (v2.28 / ADR-114).
    screen_svc_t1_frames_dropped: AtomicU64,
    /// Total bandwidth bytes saved by dropping T1 frames (v2.28 / ADR-114).
    screen_svc_saved_bytes: AtomicU64,
    /// Sender-side T0 base layer reference frame canvas (v2.28 / ADR-114).
    screen_sender_t0_canvas: std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Receiver-side T0 base layer reference frame canvas (v2.28 / ADR-114).
    screen_receiver_t0_canvas:
        std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Screen 2D Motion Vector Estimation & Displacement Compensation Configuration (v2.29 / ADR-115).
    screen_motion_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenMotionConfig>>,
    /// Total motion scroll accelerated frames emitted (v2.29 / ADR-115).
    screen_motion_frames_sent: AtomicU64,
    /// Total fallback frames when motion match failed (v2.29 / ADR-115).
    screen_motion_fallback_frames_sent: AtomicU64,
    /// Total bandwidth bytes saved by motion scroll strip compression (v2.29 / ADR-115).
    screen_motion_saved_bytes: AtomicU64,
    /// Sender-side motion estimation reference frame canvas (v2.29 / ADR-115).
    screen_sender_motion_canvas:
        std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Screen Spatial Tile-Grid Decomposition Configuration (v2.30 / ADR-116).
    screen_tile_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTileConfig>>,
    /// Total spatial tile-grid frames emitted (v2.30 / ADR-116).
    screen_tile_frames_sent: AtomicU64,
    /// Total dirty tiles emitted (v2.30 / ADR-116).
    screen_tile_dirty_tiles_sent: AtomicU64,
    /// Total unchanged tiles skipped (v2.30 / ADR-116).
    screen_tile_skipped_count: AtomicU64,
    /// Total bandwidth bytes saved by skipping unchanged tiles (v2.30 / ADR-116).
    screen_tile_saved_bytes: AtomicU64,
    /// Sender-side spatial tile-grid reference frame canvas (v2.30 / ADR-116).
    screen_sender_tile_canvas:
        std::sync::Arc<std::sync::RwLock<Option<tetherly_core::ScreenFrame>>>,
    /// Screen Spatial Tile Dictionary Cache Configuration (v2.31 / ADR-117).
    screen_tile_cache_config:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTileCacheConfig>>,
    /// Sender-side tile dictionary cache (v2.31 / ADR-117).
    screen_tile_cache_dict: std::sync::Arc<Mutex<tetherly_core::ScreenTileDictionary>>,
    /// Receiver-side tile dictionary cache slots (v2.31 / ADR-117).
    screen_tile_cache_receiver: std::sync::Arc<Mutex<Vec<Option<Vec<u8>>>>>,
    /// Total tile cache hits (zero-payload reuse) (v2.31 / ADR-117).
    screen_tile_cache_hits: AtomicU64,
    /// Total tile cache misses (compressed patch transmission) (v2.31 / ADR-117).
    screen_tile_cache_misses: AtomicU64,
    /// Total bandwidth bytes saved by zero-payload cache hits (v2.31 / ADR-117).
    screen_tile_cache_saved_bytes: AtomicU64,
    /// Screen Foveated Focus Awareness & Priority Scheduling Configuration (v2.32 / ADR-118).
    screen_focus_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenFocusConfig>>,
    /// Total Priority 0 (Focus Zone) tiles sent with zero decimation (v2.32 / ADR-118).
    screen_focus_tiles_sent: AtomicU64,
    /// Total Priority 1 (Peripheral Zone) tiles sent on cadence refresh (v2.32 / ADR-118).
    screen_focus_peripheral_sent: AtomicU64,
    /// Total Priority 1 (Peripheral Zone) tiles skipped due to foveated decimation (v2.32 / ADR-118).
    screen_focus_peripheral_skipped: AtomicU64,
    /// Total bandwidth bytes saved by peripheral foveated tile decimation (v2.32 / ADR-118).
    screen_focus_saved_bytes: AtomicU64,
    /// Screen tile-level adaptive palette compression configuration (v2.33 / ADR-119).
    screen_tile_palette_config:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTilePaletteConfig>>,
    /// Total solid color tiles compressed (v2.33 / ADR-119).
    screen_tile_palette_solid_count: AtomicU64,
    /// Total bi-level bitmap tiles compressed (v2.33 / ADR-119).
    screen_tile_palette_bilevel_count: AtomicU64,
    /// Total 16-color indexed palette tiles compressed (v2.33 / ADR-119).
    screen_tile_palette_palette_count: AtomicU64,
    /// Total truecolor tiles fallback (v2.33 / ADR-119).
    screen_tile_palette_truecolor_count: AtomicU64,
    /// Total bandwidth bytes saved by tile palette compression (v2.33 / ADR-119).
    screen_tile_palette_saved_bytes: AtomicU64,
    /// Screen tile-level predictive filter & reversible color transform configuration (v2.34 / ADR-120).
    screen_tile_predict_config:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTilePredictConfig>>,
    /// Total truecolor tiles compressed using predictive filter pipeline (v2.34 / ADR-120).
    screen_tile_predict_tiles_count: AtomicU64,
    /// Total bandwidth bytes saved by tile predictive filter pipeline (v2.34 / ADR-120).
    screen_tile_predict_saved_bytes: AtomicU64,
    /// Screen tile presentation transaction and double-buffered swap configuration (v2.35 / ADR-121).
    screen_tile_present_config:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTilePresentConfig>>,
    /// Total presentation transactions committed (v2.35 / ADR-121).
    screen_tile_present_committed_txs: AtomicU64,
    /// Total frames swapped atomically into the front display buffer (v2.35 / ADR-121).
    screen_tile_present_swapped_frames: AtomicU64,
    /// Total visual tear occurrences prevented by atomic staging (v2.35 / ADR-121).
    screen_tile_present_torn_prevented: AtomicU64,
    /// Cumulative swap latency in microseconds (v2.35 / ADR-121).
    screen_tile_present_total_latency_us: AtomicU64,
    /// Screen streaming tile-level fast retransmission and micro-NACK configuration (v2.36 / ADR-122).
    screen_tile_nack_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTileNackConfig>>,
    /// Sender bounded ring-buffer of recent dirty tiles for instant retransmission (v2.36 / ADR-122).
    screen_tile_resend_buffer:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTileResendBuffer>>,
    /// Total tile-level micro-NACK requests sent (v2.36 / ADR-122).
    screen_tile_nack_requests_sent: AtomicU64,
    /// Total tiles retransmitted upon micro-NACK requests (v2.36 / ADR-122).
    screen_tile_nack_tiles_retransmitted: AtomicU64,
    /// Total presentation transactions degraded-committed due to timeout or max retries (v2.36 / ADR-122).
    screen_tile_nack_degraded_commits: AtomicU64,
    /// Screen streaming dynamic tile saliency and tiered priority scheduling configuration (v2.37 / ADR-123).
    screen_tile_saliency_config:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTileSaliencyConfig>>,
    /// Cumulative count of critical-tier tiles sent (v2.37 / ADR-123).
    screen_tile_saliency_critical_tiles: AtomicU64,
    /// Cumulative count of normal-tier tiles sent (v2.37 / ADR-123).
    screen_tile_saliency_normal_tiles: AtomicU64,
    /// Cumulative count of background-tier tiles sent (v2.37 / ADR-123).
    screen_tile_saliency_background_tiles: AtomicU64,
    /// Cumulative count of background-tier tiles skipped during network congestion (v2.37 / ADR-123).
    screen_tile_saliency_background_skipped: AtomicU64,
    /// Configuration for screen tile dynamic multi-resolution Level-of-Detail (LoD) downsampling (v2.38 / ADR-124).
    screen_tile_lod_config: std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTileLodConfig>>,
    /// Cumulative count of full-resolution Lod0 tiles sent (v2.38 / ADR-124).
    screen_tile_lod0_tiles: AtomicU64,
    /// Cumulative count of half-resolution Lod1 tiles sent (v2.38 / ADR-124).
    screen_tile_lod1_tiles: AtomicU64,
    /// Cumulative count of quarter-resolution Lod2 tiles sent (v2.38 / ADR-124).
    screen_tile_lod2_tiles: AtomicU64,
    /// Cumulative bytes saved via LoD downsampling (v2.38 / ADR-124).
    screen_tile_lod_bytes_saved: AtomicU64,
    /// Configuration for screen dynamic tile MTU chunking and pacing (v2.39 / ADR-125).
    screen_tile_batch_config:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTileBatchConfig>>,
    /// Cumulative count of tile batches sent (v2.39 / ADR-125).
    screen_tile_batches_sent: AtomicU64,
    /// Cumulative count of tile chunks sent (v2.39 / ADR-125).
    screen_tile_chunks_sent: AtomicU64,
    /// Cumulative payload bytes across all tile batch chunks sent (v2.39 / ADR-125).
    screen_tile_batch_bytes_total: AtomicU64,
    /// Cumulative count of pacing delays applied between chunks (v2.39 / ADR-125).
    screen_tile_batch_pacing_pauses: AtomicU64,
    /// Active tile batch reassembly tracking on the receiver (v2.39 / ADR-125).
    screen_tile_batch_receiver_state: Mutex<Option<TileBatchReceiverState>>,
    /// Configuration for screen tile local motion estimation and displacement compensation (v2.40 / ADR-126).
    screen_tile_motion_config:
        std::sync::Arc<std::sync::RwLock<tetherly_core::ScreenTileMotionConfig>>,
    /// Cumulative count of tiles compressed using local motion displacement (v2.40 / ADR-126).
    screen_tile_motion_tiles_sent: AtomicU64,
    /// Cumulative count of tiles falling back from motion estimation to other subcodecs (v2.40 / ADR-126).
    screen_tile_motion_fallback_tiles_sent: AtomicU64,
    /// Cumulative payload bytes saved via tile motion displacement (v2.40 / ADR-126).
    screen_tile_motion_bytes_saved: AtomicU64,
    /// Total annotations added (v2.19 / ADR-105).
    screen_annotation_count: AtomicU64,
    /// Total laser pointer coordinate updates (v2.19 / ADR-105).
    screen_laser_updates: AtomicU64,
    /// Client-side outbound channel for raw InnerFrames (v2.19 / ADR-105).
    screen_client_out: AsyncMutex<Option<mpsc::Sender<InnerFrame>>>,
    /// Active display ID for screen capture (ADR-097). Defaults to 0 (Primary).
    screen_active_display_id: AtomicU8,
    /// Known displays available on this host (ADR-097).
    screen_displays: Mutex<Vec<tetherly_core::ScreenDisplayInfo>>,
    /// Count of display switch operations executed during runtime (ADR-097).
    screen_display_switches_count: AtomicU64,
    /// Timestamp (us) of last display switch (ADR-097).
    screen_last_display_switch_us: AtomicU64,
    /// Screen streaming privacy mode (curtain blanking) enabled flag (ADR-098).
    screen_privacy_enabled: AtomicBool,
    /// Screen streaming host physical input lockout enabled flag (ADR-098).
    screen_privacy_lock_input: AtomicBool,
    /// Screen streaming blanking method identifier (ADR-098).
    screen_privacy_blanking_method: Mutex<String>,
    /// Timestamp (us) of last privacy mode change (ADR-098).
    screen_privacy_last_change_us: AtomicU64,
    /// Damage tracker for screen frames (ADR-089).
    screen_damage_tracker: Mutex<ScreenDamageTracker>,
    /// Previous frame bytes for difference detection (ADR-089).
    screen_prev_frame: Mutex<Option<Vec<u8>>>,
    /// §218-d: `site:thread-name` of the last heavy encode-path stage
    /// executed inside its `spawn_blocking` closure (empty until the first
    /// encode lands). tokio names worker and blocking-pool threads
    /// identically, so pool identity comes from the probe sites themselves —
    /// these sites record only from inside a blocking closure, and tokio's
    /// `spawn_blocking` contract guarantees the closure never runs on a
    /// runtime worker.
    screen_encode_thread: std::sync::Mutex<String>,
    /// §218-d: `site:thread-name` of the last heavy encode-path execution
    /// outside any blocking closure, if any. Non-empty means a heavy path
    /// bypassed the blocking pool — the exact regression §218-d prevents.
    screen_inline_encode_thread: std::sync::Mutex<String>,
    /// Global admission budget for file-channel handlers. LAN and overlay
    /// listeners share this semaphore so alternate paths cannot multiply the
    /// number of pre-auth sockets beyond the process-wide bound.
    file_admission: Arc<Semaphore>,
    /// Global admission budget for inbound control/input/screen handlers.
    handshake_admission: Arc<Semaphore>,
    shutdown: watch::Sender<bool>,
    requested_exit_code: AtomicI32,
    overlay: Mutex<OverlayStatus>,
    /// ANCS ingress. Present only when a transport was attached.
    ancs: Mutex<Option<AncsIngress>>,
    /// Synthetic peer id for the ANCS phone (ANCS is not a Noise session).
    ancs_source: DeviceId,
    /// Apps allowed to show "open". Empty until config/UI supplies rules.
    allowlist: Mutex<OpenAllowlist>,
    started_at: std::time::Instant,
    node_name: Mutex<String>,
    advertise: AtomicBool,
    reconnect: AtomicBool,
    advertise_stop: Mutex<Option<watch::Sender<bool>>>,
    telemetry: Arc<TrafficTelemetry>,
    local_caps: Mutex<std::collections::HashSet<String>>,
    blocked: Mutex<crate::store::BlockedTable>,
    blocked_version: AtomicU64,
    screen_streaming_active: AtomicBool,
    auto_accept_trusted: AtomicBool,
    auto_accepted_count: AtomicU64,
    discovered: Mutex<HashMap<String, DiscoveredPeerInfo>>,
    rescan_trigger: broadcast::Sender<()>,
    opener: Mutex<Arc<dyn tetherly_core::Opener>>,
    notifier: Mutex<Arc<dyn Notifier>>,
    notify_config: Mutex<NotifyBannerConfig>,
    notify_dispatched_count: AtomicU64,
    notify_suppressed_count: AtomicU64,
    sys_probe: Mutex<Arc<dyn crate::platform::SysProbe>>,
    heartbeat_config: Mutex<HeartbeatConfig>,
    link_trackers: Mutex<HashMap<DeviceId, PeerLinkTracker>>,
    /// Raised when a live session ends so the reconnect loop redials now
    /// instead of finishing a backoff sleep left over from earlier failures.
    reconnect_wake: tokio::sync::Notify,
    /// Wakes the idle 62.5 Hz screen frame pump as soon as streaming starts.
    screen_pump_wake: Arc<tokio::sync::Notify>,
    /// Wakes the 33 Hz reverse-dwell heartbeat when an edge push pins.
    reverse_dwell_wake: tokio::sync::Notify,
    /// Peers with an overlay→LAN promotion probe in flight.
    lan_promotions: InflightSet,
    audit_engine: Mutex<AuditEngine>,
    message_engine: Mutex<MessageEngine>,
    outbox_engine: Mutex<OutboxEngine>,
    profiles: Mutex<ProfileTable>,
    auto_accept_policy: Mutex<AutoAcceptPolicy>,
    clipboard_policy: Mutex<ClipboardPolicy>,
    clip_auto_synced_out_count: AtomicU64,
    clip_auto_synced_in_count: AtomicU64,
    clip_sensitive_blocked_count: AtomicU64,
    last_auto_sync_hash: Mutex<Option<String>>,
    /// Clip::change_token at the last auto-sync read (None = read next).
    last_clip_token: Mutex<Option<u64>>,
    /// Serialize clipboard dispatches so polling and explicit sends cannot
    /// create competing sequence numbers or duplicate retries.
    clipboard_send_lock: AsyncMutex<()>,
    /// Bounded per-peer clipboard delivery state owned by the clipboard module.
    clipboard_delivery: Mutex<clipboard::ClipboardDeliveryState>,
    handoff_policy: Mutex<HandoffPolicy>,
    handoff_inbox: Mutex<HandoffInboxTable>,
    /// §186: per-source rate limit ahead of the fsync'd inbox rewrite.
    handoff_limiter: Mutex<tetherly_core::HandoffLimiter>,
    /// §190: per-source rate limit ahead of the media state machine + events.
    media_limiter: Mutex<tetherly_core::MediaLimiter>,
    handoff_seq: AtomicU64,
    media_policy: Mutex<MediaControlPolicy>,
    local_media_state: Mutex<MediaStateFrame>,
    media_executor: Mutex<Arc<dyn crate::runtime::media::MediaExecutor>>,
    peer_media_states: Mutex<HashMap<String, MediaStateFrame>>,
    media_cmd_seq: AtomicU64,
    battery_policy: Mutex<BatteryPolicy>,
    local_battery_state: Mutex<BatteryStateFrame>,
    peer_battery_states: Mutex<HashMap<String, BatteryStateFrame>>,
    locator_policy: Mutex<LocatorPolicy>,
    active_locate_ring: Mutex<Option<ActiveLocateRing>>,
    peer_last_locate_req_ms: Mutex<HashMap<String, u64>>,
    locate_req_seq: AtomicU64,
    local_actions: Mutex<Vec<LocalActionDefinition>>,
    action_policy: Mutex<ActionPolicy>,
    peer_remote_actions: Mutex<HashMap<String, Vec<ActionItem>>>,
    peer_last_action_trigger_ms: Mutex<HashMap<String, u64>>,
    action_trigger_seq: AtomicU64,
    action_results_cache: Mutex<VecDeque<ActionResultFrame>>,
    focus_policy: Mutex<FocusPolicy>,
    local_focus_state: Mutex<FocusStateFrame>,
    peer_focus_states: Mutex<HashMap<String, FocusStateFrame>>,
    topology_layout: Mutex<TopologyLayout>,
    topology_policy: Mutex<TopologyPolicy>,
    peer_topologies: Mutex<HashMap<String, TopologyStateFrame>>,
    /// Per-peer monotonic `TopologyStateFrame::revision` high-water mark.
    topology_last_seen_rev: Mutex<HashMap<String, u64>>,
    /// 5s anti-resurrection suppression for legacy v0.6.1 peers without CRDT.
    topology_unlink_suppress: Mutex<HashMap<String, std::time::Instant>>,
    /// Serializes `topology_broadcast_state` so outbound `TopologyStateFrame`s
    /// always snapshot and enqueue in monotonic `revision` order.
    topology_broadcast_lock: Arc<AsyncMutex<()>>,
    /// Persisted last-known hostname per peer `DeviceId` string.
    peer_names: Mutex<HashMap<String, String>>,
    cursor_last_pos: Mutex<(i32, i32)>,
    input_policy: Mutex<InputTunnelPolicy>,
    input_policy_version: AtomicU64,
    input_policy_enabled: AtomicBool,
    input_allow_inbound: AtomicBool,
    input_lock_mode_both: AtomicBool,
    input_crossing_modifier: AtomicU8,
    topology_policy_enabled: AtomicBool,
    active_input_tunnel: Mutex<Option<ActiveInputTunnelSession>>,
    /// Single atomic manual-lock state: `0` = unlocked, `u64::MAX` = indefinite
    /// manual lock, `1..u64::MAX` = timed manual lock expiration (`unix_ms`).
    input_manual_lock_state: AtomicU64,
    input_fullscreen_locked: AtomicBool,
    last_fullscreen_toast_ms: AtomicU64,
    /// Persistent fractional wheel remainder `(dx_rem, dy_rem)` for physical roaming.
    input_wheel_rem: Mutex<(f64, f64)>,
    /// Persistent fractional wheel remainder `(dx_rem, dy_rem)` for non-embedded remote sessions.
    rd_wheel_rem: Mutex<(f64, f64)>,
    hotkeys_config: Mutex<crate::store::HotkeysConfig>,
    hotkey_peer_slots: Mutex<Vec<String>>,
    /// ADR-138 remote desktop session — single slot. In-memory only: a crash
    /// resets to no session by construction (sessions are transient).
    pub(crate) remote_session: Mutex<Option<crate::runtime::input::RemoteSessionState>>,
    /// ADR-138 session-scoped keymap: the host's suggested preset from the
    /// session resp (e.g. "mac_to_windows"). Applied for the lifetime of the
    /// session so the controller's keystrokes remap as the target expects;
    /// cleared on close. In-memory only, like the session itself.
    pub(crate) remote_session_keymap: Mutex<Option<String>>,
    /// ADR-138: set when the host auto-allowed screen streaming only because
    /// the session handshake implied consent (accept path with no prior
    /// Allowed|Streaming). On session teardown the auto-grant is revoked —
    /// an explicit operator allow granted before the session survives it.
    pub(crate) remote_session_auto_allowed: std::sync::atomic::AtomicBool,
    /// Dedicated outbound 45719 input channel for an active embedded Remote
    /// Desktop session (`embedded = true`). Kept separate from physical
    /// roaming's `input_out` / `active_input_tunnel` / `input_engine` so opening,
    /// driving, or closing embedded RD never disrupts neighbor roaming.
    pub(crate) remote_session_input:
        Mutex<Option<crate::runtime::input::RemoteSessionInputChannel>>,
    /// Single-flight gate preventing concurrent `remote_session_start` calls
    /// from racing across `.await` points.
    pub(crate) remote_session_starting: std::sync::atomic::AtomicBool,
    /// ADR-140: Fail-closed authorization slot for mobile peers dialing 45720
    /// (`screenrole=source`) and 45719 (`inputrole=target`) in reverse.
    pub(crate) pending_reverse_mirror: Mutex<Option<PendingReverseMirror>>,
    pub(crate) reverse_mirror_notify: tokio::sync::Notify,
    /// Active remote session quality preset name (e.g. "smooth").
    pub(crate) remote_session_preset: Mutex<Option<String>>,
    /// Most recent fatal/active screen stream error message surfaced to remote status callers.
    pub(crate) screen_last_error: Mutex<Option<String>>,
    /// Test/operator gate that pauses the controller's session heartbeat
    /// loop (the keepalive that refreshes the host's session slot). Pausing
    /// is how "silence" is simulated now that the heartbeat actually keeps
    /// the host slot alive.
    pub(crate) session_heartbeat_paused: std::sync::atomic::AtomicBool,
    /// Last time a four-finger swipe was dropped for "not controlling"
    /// (throttles the debug log so stray swipes don't spam).
    pub(crate) gesture_swipe_last_ignored_ms: std::sync::atomic::AtomicU64,
    /// Sticky app-switch chord state (macOS-continuity semantics): the first
    /// app-switch swipe injects Alt down + a Tab tap and HOLDS the modifier;
    /// each subsequent swipe within the silence window injects only another
    /// Tab tap (plus a Shift adjust when direction flips), and a silent
    /// commit deadline releases Alt. Held as events, not bits, so a forced
    /// commit replays exactly what was pressed — including Shift, which may
    /// have been injected mid-chord to reverse direction.
    pub(crate) gesture_sticky_chord: Mutex<tetherly_core::gesture_map::StickyChordState>,
    /// Active gesture→intent table for the gesture forwarding layer.
    /// Defaults mirror macOS trackpad semantics; a saved config overrides.
    pub(crate) gesture_map: Mutex<tetherly_core::gesture_map::GestureMap>,
    /// Receiver seq-decision ring `(seq, accepted)` mirrored from the
    /// client-loop receiver for diagnostics (cliff-vs-duplicate triage).
    pub(crate) screen_seq_trace: Mutex<Vec<(u64, bool)>>,
    /// Input-engine decision ring (v0.2.30): the last
    /// [`input::INPUT_TRACE_CAP`] seat/crossing/attach/release decisions,
    /// served by `GET /api/input/trace`. Lets an operator triage a roaming
    /// stint on a daemon whose log level cannot be raised (the Windows
    /// SYSTEM service) without SSH'ing into its log file.
    pub(crate) input_trace: Mutex<VecDeque<input::InputTraceEntry>>,
    /// Monotonic generation shared by both screen roles. Every replacement
    /// claims a new value; all session-scoped state is owned by this token.
    pub(crate) screen_session_gen: std::sync::atomic::AtomicU64,
    /// Monotonic generation of the active 45720 server channel. Each
    /// `attach_screen_server` mirrors its ownership token here.
    pub(crate) screen_channel_gen: std::sync::atomic::AtomicU64,
    /// Monotonic generation of the active 45720 client (viewer) channel.
    /// Each `attach_screen_client` mirrors its ownership token here.
    pub(crate) screen_client_gen: std::sync::atomic::AtomicU64,
    /// Serializes screen registration writes with generation-owned teardown.
    /// The generation check and all slot clears must be one critical section;
    /// otherwise an old task can check ownership, yield, and clear a successor.
    pub(crate) screen_registration: AsyncMutex<()>,
    /// Per-peer handles of running inbound input-client tasks (`45719`).
    /// Keying by `DeviceId` aborts stacked reconnects from the SAME peer while
    /// allowing 3+ devices to hold idle pre-armed channels simultaneously
    /// without ping-pong aborting each other every second.
    input_client_task: Mutex<HashMap<DeviceId, (u64, tokio::task::JoinHandle<()>)>>,
    /// Single-dialer gate for `open_input`. Concurrent callers (link watcher
    /// tick, takeover attach, UI) must not open competing connections to the
    /// same peer: the loser's session would become a zombie and flip
    /// `input_out` back and forth.
    input_dialing: std::sync::atomic::AtomicBool,
    /// Instant of the last ghost-roam attach kick. The drive-path guard
    /// fires per input event; without this gate a 1000 Hz hook stream would
    /// spawn a request storm and each pre-arm would overwrite the previous
    /// session (the resp of the dropped session then dead-ends, CI m3_11).
    /// `Instant` (monotonic), not wall clock: an NTP step must not stall the
    /// rescue path.
    input_attach_kick_at: Mutex<Option<std::time::Instant>>,
    /// Ghost-roam attach in flight: CAS-dedupes drive-kick and watcher
    /// auto-attach so two attaches within the pre-arm-to-open window do not
    /// overwrite each other's pre-arm (the loser's resp is then dropped by
    /// session-id mismatch — safe but wasteful and audit-noisy).
    input_attaching: std::sync::atomic::AtomicBool,
    /// Instant of the last automatic direction flip (cooldown between flips).
    last_auto_reverse: Mutex<Option<std::time::Instant>>,
    /// Auto-reverse dwell state: start of the current sustained edge push and
    /// the instant of the last boundary-touching event (gap-continuity check:
    /// a push counts as sustained only while touch events keep arriving).
    reverse_arm_since: Mutex<Option<std::time::Instant>>,
    reverse_last_tick: Mutex<Option<std::time::Instant>>,
    /// Pinned dwell heartbeat (v0.2.25): `(touched_at, x, y, width, height)`.
    reverse_pinned_touch: Mutex<Option<ReversePinnedTouch>>,
    /// Zone-entered gate (v0.2.27): set once a physical event places the
    /// cursor OUTSIDE the reverse-trigger zone during the current Target
    /// session. The entry placement parks the incoming cursor ON the shared
    /// edge — inside that zone — so until the cursor demonstrably moves
    /// into the screen, no reverse dwell may arm: micro hand jitter at the
    /// parked position (or a late entry-warp echo) must not bounce the
    /// session back seconds after entry (production 18:16: entry parked at
    /// py=0, accum_px=0, a jitter sequence armed the dwell and the pinned
    /// heartbeat completed it — control snapped back to Windows 7s after
    /// the user's push had landed). Reset per session by
    /// `reset_reverse_arming_state` on accept.
    reverse_zone_dirty: std::sync::atomic::AtomicBool,
    /// v0.2.33: this Target session's screen is still owned by the LOCAL
    /// user — the session came from a pre-arm accept (no entry placement)
    /// or the controller's Leave already handed the cursor back. A push
    /// into the shared edge is then the same gesture as a controller-side
    /// crossing and uses the controller's speed gate (fast push now, slow
    /// push after the short dwell) instead of the parked-entry misfire
    /// fences. Cleared by `reset_reverse_arming_state` (accept, Enter).
    reverse_local_owner: std::sync::atomic::AtomicBool,
    /// Target-side input apply counters (v0.2.31, mirrored from the pump's
    /// `InputClient` after every frame so `GET /api/input` can show them
    /// without reaching into the pump task): frames applied, frames
    /// silently dropped by the seq monotonic check, and inbound
    /// Button/Wheel/Key frames received. Process lifetime, never reset.
    input_rx_applied: std::sync::atomic::AtomicU64,
    input_rx_dropped: std::sync::atomic::AtomicU64,
    input_rx_buttons: std::sync::atomic::AtomicU64,
    input_rx_wheel: std::sync::atomic::AtomicU64,
    input_rx_keys: std::sync::atomic::AtomicU64,
    input_rx_moves_coalesced: std::sync::atomic::AtomicU64,
    input_rx_burst_max: std::sync::atomic::AtomicU64,
    input_apply_last_us: std::sync::atomic::AtomicU64,
    input_apply_max_us: std::sync::atomic::AtomicU64,
    input_tx_moves_coalesced: std::sync::atomic::AtomicU64,
    input_capture_coalesced: std::sync::atomic::AtomicU64,
    input_tx_last_activity_ms: std::sync::atomic::AtomicU64,
    /// Controller-side Button frames handed to the send path.
    input_tx_buttons: std::sync::atomic::AtomicU64,
    /// Distance arming for auto-reverse: accumulated physical movement (px)
    /// since the mouse was last idle for REVERSE_RESET_AFTER_MS. A freshly
    /// plugged-in or merely bumped mouse must traverse a real range before
    /// it may take over; its last cursor position feeds the coordinate-delta
    /// accumulation (Windows hooks report no per-event deltas).
    reverse_move_accum_px: std::sync::atomic::AtomicI64,
    /// Set when the DRIVE path itself crossed Local->Remote (this node
    /// started roaming as the controller with its own edge crossing). The
    /// target's engine also sits in Remote while being controlled
    /// (`resume_remote`) — an engine Remote->Local oscillation there must
    /// not be mistaken for a roaming-stint end.
    roaming_own_crossing: std::sync::atomic::AtomicBool,
    reverse_last_move: Mutex<Option<std::time::Instant>>,
    reverse_last_pos: Mutex<Option<(i32, i32)>>,
    /// Async runtime handle captured at startup: the capture-hook thread has
    /// no runtime context but must be able to spawn the takeover attach.
    rt_handle: Mutex<Option<tokio::runtime::Handle>>,
    virtual_display_policy: Mutex<VirtualDisplayPolicy>,
    active_virtual_display: Mutex<Option<ActiveVirtualDisplaySession>>,
    audio_routing_policy: Mutex<AudioRoutingPolicy>,
    active_audio_routing: Mutex<Option<ActiveAudioRoutingSession>>,
    camera_policy: Mutex<CameraPolicy>,
    active_camera: Mutex<Option<ActiveCameraSession>>,
    microphone_policy: Mutex<MicrophonePolicy>,
    active_microphone: Mutex<Option<ActiveMicrophoneSession>>,
    bench_policy: Mutex<BenchPolicy>,
    active_bench: Mutex<Option<ActiveBenchSession>>,
    last_bench_report: Mutex<Option<BenchReportFrame>>,
    bandwidth_profiles: Mutex<BandwidthProfileTable>,
    pub(crate) drag_controller: Mutex<DragController>,
    pub(crate) drag_target: Mutex<DragTarget>,
    /// Pending receiver-side drag sessions awaiting their first byte:
    /// `drag_id -> {source peer, registered at}`, populated when a
    /// `RemoteDropConfirm` arrives and consumed when the first inbound
    /// `FileOffer` claims it. Entries carry their registration time so a
    /// confirm whose transfer never arrived (crash, dropped connection)
    /// ages out instead of mis-claiming an unrelated later offer.
    pub(crate) pending_drag_drops: Mutex<HashMap<u64, PendingDragDrop>>,
    /// `transfer_id -> (source peer, drag_id)` linking an accepted inbound
    /// transfer back to the drag session that originated it, so the
    /// completion hook can settle MOTW + reveal with the real source
    /// attribution. Populated when the first FileOffer of a drag arrives.
    pub(crate) transfer_drag_ids: Mutex<HashMap<String, (DeviceId, u64)>>,
    /// v0.2.89 cross-screen drag handoff (probe, staging, echo filter).
    pub(crate) drag_handoff: Mutex<drag_handoff::DragHandoffState>,
    /// v0.3.0 native receive-side drag (Windows `drag-source` helper).
    pub(crate) native_drag: Mutex<drag_native::NativeDragState>,
    /// v0.2.89 shelf: local registered files + peers' catalogs.
    pub(crate) shelf: Mutex<shelf::ShelfState>,
    /// §6.3 tray takeover: who owns the desktop tray surface. `client`
    /// claims mean the built-in tray hides itself; the watchdog (spawned by
    /// the daemon binary) reclaims via [`Node::tray_keepalive`] silence.
    tray_owner: Mutex<tetherly_api::TrayOwner>,
    /// Last shell keepalive instant (node `Clock` unix_ms) while
    /// `tray_owner == Client`; the Clock seam keeps the reclaim testable.
    tray_keepalive: Mutex<Option<u64>>,
    /// Whether the SSE link had a shell subscriber since the last claim —
    /// the watchdog's fallback signal when the shell never speaks keepalive.
    pub(crate) tray_sse_seen: std::sync::atomic::AtomicBool,
    /// Number of currently connected Tauri-shell SSE streams (Write-tier
    /// `Tetherly-Client: tauri/...`). Used alongside monotonic `tray_keepalive`
    /// so Windows Modern Standby / OS sleep does not falsely trigger daemon tray
    /// reclaim while the shell's loopback SSE socket is still open.
    pub(crate) active_tray_sse: std::sync::atomic::AtomicUsize,
    /// Serializes `reconcile_listeners()` across startup, network poll, and OS wake.
    pub(crate) reconcile_listeners_lock: AsyncMutex<()>,
    /// Abort handles for active non-control / control TCP accept tasks keyed by
    /// their bound `SocketAddr` so evicted/stale interfaces stop accepting and
    /// drop their underlying OS listener before any rebind on the same IP.
    pub(crate) bound_listener_handles: Mutex<HashMap<SocketAddr, tokio::task::AbortHandle>>,
    relay_config: Mutex<RelayConfig>,
    relay_status: Mutex<RelayRuntimeStatus>,
    relay_notify: Arc<tokio::sync::Notify>,
    relay_synth_seq: AtomicU32,
    pub(crate) airplay: Arc<crate::airplay::AirPlayManager>,
    pub(crate) airplay_binary_override: Mutex<Option<String>>,
    update_config: Mutex<UpdateConfig>,
    update_state: Mutex<UpdateRuntimeState>,
    update_notify: Arc<tokio::sync::Notify>,
}

/// Value of `Shared.pending_drag_drops`.
#[derive(Debug, Clone)]
pub(crate) struct PendingDragDrop {
    pub(crate) peer: DeviceId,
    pub(crate) registered_ms: u64,
    /// File offers of this drop still expected (v0.2.89 multi-file drag).
    pub(crate) remaining: u32,
}

/// Per-node bidirectional screen audio state (keyed by `Shared` heap address
/// and cleaned on `Drop` so `lifecycle.rs` needs no edits).
pub(crate) struct ScreenAudioState {
    pub(crate) enabled: AtomicBool,
    pub(crate) muted: AtomicBool,
    pub(crate) frames_tx: AtomicU64,
    pub(crate) frames_rx: AtomicU64,
    pub(crate) capture_active: AtomicBool,
    pub(crate) capture_starts: AtomicU64,
    pub(crate) capture_stops: AtomicU64,
    pub(crate) wake: tokio::sync::Notify,
    #[cfg(test)]
    pub(crate) force_capture_supported_for_test: AtomicBool,
    pub(crate) backend: Mutex<String>,
}

impl Default for ScreenAudioState {
    fn default() -> Self {
        let backend = crate::screen::audio::backend_name();
        Self {
            enabled: AtomicBool::new(true),
            muted: AtomicBool::new(false),
            frames_tx: AtomicU64::new(0),
            frames_rx: AtomicU64::new(0),
            capture_active: AtomicBool::new(false),
            capture_starts: AtomicU64::new(0),
            capture_stops: AtomicU64::new(0),
            wake: tokio::sync::Notify::new(),
            #[cfg(test)]
            force_capture_supported_for_test: AtomicBool::new(false),
            backend: Mutex::new(backend.to_string()),
        }
    }
}

fn screen_audio_registry() -> &'static Mutex<HashMap<usize, Arc<ScreenAudioState>>> {
    static REG: std::sync::OnceLock<Mutex<HashMap<usize, Arc<ScreenAudioState>>>> =
        std::sync::OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Ok(mut reg) = screen_audio_registry().lock() {
            reg.remove(&(self as *const Shared as usize));
        }
    }
}

impl Shared {
    pub(crate) fn screen_audio(&self) -> Arc<ScreenAudioState> {
        let key = self as *const Shared as usize;
        let mut reg = screen_audio_registry()
            .lock()
            .expect("screen_audio_registry");
        reg.entry(key)
            .or_insert_with(|| Arc::new(ScreenAudioState::default()))
            .clone()
    }
    /// Lock the screen engine for a QoE adjustment, tolerating poisoning: an
    /// unrelated panic while holding the engine lock must cost us the quality
    /// adaptation, not the whole frame-pump task (`expect` here turned a
    /// poisoned lock into a frozen stream).
    fn screen_engine_recovered(&self) -> std::sync::MutexGuard<'_, ScreenSender> {
        match self.screen_engine.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn record_quality_metric(self: &Arc<Self>, frame: &tetherly_core::ScreenFrame) {
        let (enabled, sample_interval) = {
            let cfg = self.screen_quality_metric_config.read().unwrap();
            let qoe_active = self
                .screen_qoe_controller
                .read()
                .unwrap()
                .config()
                .is_active();
            (cfg.enabled || qoe_active, cfg.sample_interval)
        };
        if !enabled || sample_interval == 0 || frame.compressed() {
            return;
        }

        let ref_snapshot = {
            let mut ref_guard = self.screen_metric_ref_frame.write().unwrap();
            match ref_guard.as_ref() {
                None => {
                    *ref_guard = Some(frame.clone());
                    return;
                }
                Some(ref_frame) => {
                    if ref_frame.rect.w != frame.rect.w
                        || ref_frame.rect.h != frame.rect.h
                        || ref_frame.format != frame.format
                    {
                        *ref_guard = Some(frame.clone());
                        return;
                    }
                    let count = self
                        .screen_metric_counter
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let due = (count + 1) % (sample_interval as u64) == 0;
                    let prev = due.then(|| ref_frame.clone());
                    *ref_guard = Some(frame.clone());
                    match prev {
                        Some(p) => p,
                        None => return,
                    }
                }
            }
        };

        let Ok(permit) = self.screen_metric_admission.clone().try_acquire_owned() else {
            return;
        };
        let rt = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.rt_handle.lock().ok().and_then(|g| g.clone()));
        let frame_owned = frame.clone();
        let shared = Arc::clone(self);
        if let Some(handle) = rt {
            handle.spawn_blocking(move || {
                let _permit = permit;
                shared.compute_and_apply_quality_metric(
                    &frame_owned,
                    &ref_snapshot,
                    sample_interval,
                );
            });
        } else {
            drop(permit);
            self.compute_and_apply_quality_metric(&frame_owned, &ref_snapshot, sample_interval);
        }
    }

    fn compute_and_apply_quality_metric(
        &self,
        frame: &tetherly_core::ScreenFrame,
        ref_frame: &tetherly_core::ScreenFrame,
        sample_interval: u8,
    ) {
        if let (Ok(mse), Ok(psnr), Ok(ssim)) = (
            frame.compute_mse(ref_frame),
            frame.compute_psnr(ref_frame),
            frame.compute_ssim(ref_frame),
        ) {
            let mut state = self.screen_quality_metric_state.write().unwrap();
            state.evaluated_frames += 1;
            state.sum_mse += mse;
            state.sum_psnr_db += psnr;
            state.sum_ssim += ssim;
            state.last_psnr_db = psnr;
            state.last_ssim = ssim;

            // ADR-111 / v2.25: Autonomous Closed-Loop QoE Adaptation
            let now_us = self.clock.unix_us();
            let metric_rep = tetherly_core::ScreenQualityMetricReport {
                ok: true,
                enabled: true,
                sample_interval,
                evaluated_frames: state.evaluated_frames,
                avg_mse: state.sum_mse / (state.evaluated_frames as f64),
                avg_psnr_db: state.sum_psnr_db / (state.evaluated_frames as f64),
                avg_ssim: state.sum_ssim / (state.evaluated_frames as f64),
                last_psnr_db: psnr,
                last_ssim: ssim,
                quality_warning: psnr < 30.0 || ssim < 0.85,
            };
            drop(state);
            let action = {
                let mut qoe = self.screen_qoe_controller.write().expect("screen_qoe");
                qoe.evaluate(&metric_rep, now_us)
            };
            match action {
                tetherly_core::ScreenQoeAction::Hold => {}
                tetherly_core::ScreenQoeAction::BoostBitrate => {
                    // QoE adjustment is best-effort: a poisoned
                    // engine lock (an invariant bug elsewhere)
                    // must degrade quality adaptation, not panic
                    // the frame-pump task and freeze the stream.
                    let mut engine = self.screen_engine_recovered();
                    let cur = engine.bitrate_bps();
                    let boosted =
                        (cur.saturating_mul(120) / 100).min(tetherly_core::SCREEN_BITRATE_MAX_BPS);
                    engine.set_bitrate_bps(boosted);
                    if let Some(sel) = &self.screen_encode_codec {
                        sel.set_bitrate_bps(boosted);
                    }
                    self.screen_source.set_bitrate_bps(boosted);
                }
                tetherly_core::ScreenQoeAction::UpgradeScale => {
                    let mut engine = self.screen_engine_recovered();
                    let cur = engine.scale_pct();
                    if cur < 100 {
                        engine.set_scale_pct(100);
                        if let Some(sel) = &self.screen_encode_codec {
                            sel.set_scale_pct(100);
                        }
                        self.screen_source.set_scale_pct(100);
                    }
                }
                tetherly_core::ScreenQoeAction::LowerQp => {
                    let mut engine = self.screen_engine_recovered();
                    let (min_qp, max_qp) = engine.qp_range();
                    let new_min = min_qp.saturating_sub(4).max(10);
                    let new_max = max_qp.saturating_sub(4).max(20);
                    engine.set_qp_range(new_min, new_max);
                }
                tetherly_core::ScreenQoeAction::ForceKeyframe => {
                    let mut engine = self.screen_engine_recovered();
                    let _ = engine.on_control(tetherly_core::ControlMsg::KeyframeRequest);
                    drop(engine);
                    self.screen_source.force_idr();
                    if let Some(sel) = &self.screen_encode_codec {
                        sel.force_idr();
                    }
                }
                tetherly_core::ScreenQoeAction::FallbackThrottle => {
                    let mut engine = self.screen_engine_recovered();
                    let cur = engine.fps_target();
                    let new_fps = cur.saturating_sub(5).max(15);
                    engine.set_fps(new_fps);
                    if let Some(sel) = &self.screen_encode_codec {
                        sel.set_fps(new_fps);
                    }
                    self.screen_source.set_fps(new_fps);
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct Node {
    shared: Arc<Shared>,
}

fn is_fatal_listener_error(err: &std::io::Error) -> bool {
    if let Some(code) = err.raw_os_error() {
        // POSIX ENETDOWN/ENETUNREACH/EADDRNOTAVAIL or Windows WSAEADDRNOTAVAIL/WSAENETDOWN/WSAENETUNREACH/WSAECONNRESET/WSAEINVAL
        #[cfg(unix)]
        if matches!(code, 19 | 50 | 51 | 49 | 99 | 100 | 101 | 102 | 22) {
            return true;
        }
        #[cfg(windows)]
        if matches!(code, 10022 | 10049 | 10050 | 10051 | 10052) {
            return true;
        }
    }
    false
}

/// One accept loop, shared by every listener (control/file/input/screen, LAN
/// and overlay). Each accepted stream is handed to `handler` on its own task;
/// accept errors back off briefly. Ends when the node shuts down.
fn node_accept_loop<F, Fut>(
    node: Node,
    listener: TcpListener,
    label: &'static str,
    handler: F,
) -> tokio::task::AbortHandle
where
    F: Fn(Node, TcpStream, SocketAddr) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<(), tetherly_net::NetError>> + Send,
{
    let mut stop = node.shared.shutdown.subscribe();
    let handler = Arc::new(handler);
    let local_addr = listener.local_addr().ok();
    tokio::spawn(async move {
        loop {
            if *stop.borrow() {
                break;
            }
            tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, addr)) => {
                            let Ok(permit) = node.shared.handshake_admission.clone().try_acquire_owned() else {
                                debug!(%addr, label, "handshake admission saturated; dropping connection");
                                drop(stream);
                                continue;
                            };
                            let node = node.clone_handle();
                            let handler = handler.clone();
                            let mut handler_stop = node.shared.shutdown.subscribe();
                            tokio::spawn(async move {
                                let result = tokio::select! {
                                    _ = wait_for_shutdown(&mut handler_stop) => Ok(()),
                                    result = async move {
                                        let _permit = permit;
                                        handler(node, stream, addr).await
                                    } => result,
                                };
                                if let Err(e) = result {
                                    debug!(%e, %addr, label, "channel");
                                }
                            });
                        }
                        Err(e) => {
                            if is_fatal_listener_error(&e) {
                                debug!(%e, ?local_addr, label, "fatal listener accept error; retiring listener");
                                if let Some(addr) = local_addr {
                                    node.shared
                                        .bound_listen_addrs
                                        .lock()
                                        .expect("bound_listen_addrs")
                                        .remove(&addr);
                                    node.shared
                                        .bound_listener_handles
                                        .lock()
                                        .expect("bound_listener_handles")
                                        .remove(&addr);
                                }
                                break;
                            }
                            debug!(%e, label, "accept");
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                    }
                }
            }
        }
    })
    .abort_handle()
}

/// File-channel accept loop with a process-wide admission budget. The permit is
/// moved into the handler task and therefore covers header parsing and the full
/// transfer lifetime. LAN and overlay listeners share the same semaphore.
fn node_file_accept_loop<F, Fut>(
    node: Node,
    listener: TcpListener,
    label: &'static str,
    handler: F,
) -> tokio::task::AbortHandle
where
    F: Fn(Node, TcpStream, SocketAddr) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<(), tetherly_net::NetError>> + Send,
{
    let mut stop = node.shared.shutdown.subscribe();
    let handler = Arc::new(handler);
    let local_addr = listener.local_addr().ok();
    tokio::spawn(async move {
        loop {
            if *stop.borrow() {
                break;
            }
            let accepted = tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() {
                        break;
                    }
                    continue;
                }
                accepted = listener.accept() => accepted,
            };
            match accepted {
                Ok((stream, addr)) => {
                    // Acquire before spawning the handler task. This keeps the
                    // admission queue bounded by the listener itself, while the
                    // select makes a waiter drop its socket on shutdown.
                    let permit = tokio::select! {
                        _ = wait_for_shutdown(&mut stop) => {
                            drop(stream);
                            break;
                        }
                        permit = node.shared.file_admission.clone().acquire_owned() => {
                            match permit {
                                Ok(permit) => permit,
                                Err(_) => {
                                    drop(stream);
                                    break;
                                }
                            }
                        }
                    };
                    let node = node.clone_handle();
                    let handler = handler.clone();
                    let mut handler_stop = node.shared.shutdown.subscribe();
                    tokio::spawn(async move {
                        let result = tokio::select! {
                            _ = wait_for_shutdown(&mut handler_stop) => Ok(()),
                            result = async move {
                                let _permit = permit;
                                handler(node, stream, addr).await
                            } => result,
                        };
                        if let Err(e) = result {
                            debug!(%e, %addr, label, "channel");
                        }
                    });
                }
                Err(e) => {
                    if is_fatal_listener_error(&e) {
                        debug!(%e, ?local_addr, label, "fatal file listener accept error; retiring listener");
                        if let Some(addr) = local_addr {
                            node.shared
                                .bound_listen_addrs
                                .lock()
                                .expect("bound_listen_addrs")
                                .remove(&addr);
                            node.shared
                                .bound_listener_handles
                                .lock()
                                .expect("bound_listener_handles")
                                .remove(&addr);
                        }
                        break;
                    }
                    debug!(%e, label, "accept");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    })
    .abort_handle()
}

/// Wait until shutdown is requested, including the already-shutdown state.
async fn wait_for_shutdown(stop: &mut watch::Receiver<bool>) {
    if *stop.borrow() {
        return;
    }
    let _ = stop.changed().await;
}

fn route_addr(table: &RouteTable, device_id: &str) -> Option<SocketAddr> {
    table
        .routes
        .iter()
        .find(|r| r.device_id == device_id)
        .and_then(|r| r.addr.parse().ok())
}

/// Route to persist after accepting an inbound session from `remote`, or
/// `None` to keep the table as is. The remote port of an inbound socket is the
/// peer's ephemeral source port, which nothing listens on, so a non-loopback
/// peer is recorded at the well-known control port instead (the same
/// convention the LAN promotion probe uses). A route learned by dialing is
/// authoritative and is only replaced when it points at a non-control port on
/// the same host — i.e. a stale ephemeral route written by older builds.
/// Loopback peers (tests, local tools) are left verbatim: rewriting them to
/// the control port would aim them at the real local daemon.
fn inbound_route_update(existing: Option<SocketAddr>, remote: SocketAddr) -> Option<SocketAddr> {
    if remote.ip().is_loopback() {
        return existing.is_none().then_some(remote);
    }
    let canonical = SocketAddr::new(remote.ip(), CONTROL_PORT);
    match existing {
        None => Some(canonical),
        Some(e) if e.ip() == remote.ip() && e.port() != CONTROL_PORT => Some(canonical),
        Some(_) => None,
    }
}

/// Addresses the reconnect loop tries for a peer, in order: the stored route,
/// then — for a non-loopback route on a non-control port — the same host at
/// the control port, so a stale ephemeral route heals itself on the next dial.
fn reconnect_candidates(table: &RouteTable, device_id: &str) -> Vec<SocketAddr> {
    let Some(route) = route_addr(table, device_id) else {
        return Vec::new();
    };
    let mut out = vec![route];
    if !route.ip().is_loopback() && route.port() != CONTROL_PORT {
        out.push(SocketAddr::new(route.ip(), CONTROL_PORT));
    }
    out
}

/// Backoff state of the reconnect loop. The failure count only means
/// something while a peer is actually down: once nothing needs dialing (the
/// peer came back inbound or via LAN promotion) or a session was just lost,
/// the next attempt must start fast instead of inheriting a 60s sleep.
#[derive(Debug, Default)]
struct ReconnectBackoff {
    attempt: u32,
}

impl ReconnectBackoff {
    /// Record one loop round: `dialed` peers were tried, `any_ok` if one connected.
    fn on_round(&mut self, dialed: usize, any_ok: bool) {
        if dialed == 0 || any_ok {
            self.attempt = 0;
        } else {
            self.attempt = self.attempt.saturating_add(1);
        }
    }

    /// A session just closed: redial immediately with a fresh schedule.
    fn on_wake(&mut self) {
        self.attempt = 0;
    }

    fn delay(&self) -> Duration {
        tetherly_core::session::backoff_delay(self.attempt)
    }
}

/// Upper bound on a reconnect TCP connect. A SYN to a dead port across the
/// EasyTier overlay is silently dropped, and the OS default (75s on macOS)
/// stalled reconnect for minutes after a peer restart.
/// How long the higher-id end waits before its own overlay→LAN promotion.
/// Both ends see each other's `lanips=` caps; dialling at the same instant
/// left two LAN sessions per peer (2026-11-14 02:04:03.352/.353). The
/// lower id promotes immediately; the higher id only acts if the peer is
/// still on overlay after this pause (lower id could not reach it).
const LAN_PROMOTION_BACKOFF: Duration = Duration::from_millis(1500);

fn lan_promotion_delay(local: &DeviceId, peer: &DeviceId) -> Duration {
    if local.as_str() < peer.as_str() {
        Duration::ZERO
    } else {
        LAN_PROMOTION_BACKOFF
    }
}

/// Per-peer single-flight set: a repeated `Caps` update must not start a
/// second LAN probe while one is still running.
#[derive(Debug, Default)]
struct InflightSet(Arc<Mutex<std::collections::HashSet<DeviceId>>>);

struct InflightGuard {
    set: Arc<Mutex<std::collections::HashSet<DeviceId>>>,
    peer: DeviceId,
}

impl InflightSet {
    fn try_begin(&self, peer: &DeviceId) -> Option<InflightGuard> {
        let mut set = self.0.lock().expect("inflight");
        set.insert(peer.clone()).then(|| InflightGuard {
            set: self.0.clone(),
            peer: peer.clone(),
        })
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.set.lock() {
            set.remove(&self.peer);
        }
    }
}

const RECONNECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

async fn connect_with_timeout(addr: SocketAddr, timeout: Duration) -> std::io::Result<TcpStream> {
    bounded_connect(addr, timeout, TcpStream::connect(addr)).await
}

async fn bounded_connect<T>(
    addr: SocketAddr,
    timeout: Duration,
    connect: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    match tokio::time::timeout(timeout, connect).await {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("connect to {addr} timed out after {timeout:?}"),
        )),
    }
}

fn parse_file_port(caps: &[String]) -> Option<u16> {
    parse_port_cap(caps, "fileport=")
}

fn parse_input_port(caps: &[String]) -> Option<u16> {
    parse_port_cap(caps, "inputport=")
}

// Test-only imports for the inline test modules below.
#[cfg(test)]
use crate::store::ActionAccessMode;
#[cfg(test)]
use tetherly_core::frame::ResourceHandoffFrame;
#[cfg(test)]
use tetherly_core::ActionTriggerFrame;
#[cfg(test)]
use tetherly_core::FocusMode;
#[cfg(test)]
use tetherly_core::HandoffStatus;
#[cfg(test)]
use tetherly_core::LocateRequestFrame;
#[cfg(test)]
use tetherly_core::LocateStopFrame;
#[cfg(test)]
use tetherly_core::MediaCommand;
#[cfg(test)]
use tetherly_core::MediaCommandFrame;
#[cfg(test)]
use tetherly_core::PlaybackState;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn table(device_id: &str, addr: &str) -> RouteTable {
        RouteTable {
            routes: vec![crate::store::Route {
                device_id: device_id.to_string(),
                addr: addr.to_string(),
            }],
        }
    }

    fn sa(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    // An inbound socket's remote port is the peer's ephemeral source port —
    // nothing ever listens there. Recording it verbatim (the v0.2.42 bug)
    // left Windows with `192.168.1.7:56857` and no way to redial the Mac.
    #[test]
    fn inbound_route_never_records_the_ephemeral_source_port() {
        assert_eq!(
            inbound_route_update(None, sa("192.168.1.7:56857")),
            Some(sa("192.168.1.7:45717"))
        );
    }

    #[test]
    fn inbound_route_keeps_a_route_learned_by_dialing() {
        // Mac's overlay route came from a successful outbound dial; a LAN
        // inbound session must not clobber it.
        assert_eq!(
            inbound_route_update(Some(sa("10.144.144.10:45717")), sa("192.168.1.6:54829")),
            None
        );
        assert_eq!(
            inbound_route_update(Some(sa("192.168.1.6:45717")), sa("192.168.1.6:54829")),
            None
        );
    }

    #[test]
    fn inbound_route_repairs_a_stale_ephemeral_route_on_the_same_host() {
        assert_eq!(
            inbound_route_update(Some(sa("192.168.1.7:56857")), sa("192.168.1.7:60001")),
            Some(sa("192.168.1.7:45717"))
        );
    }

    #[test]
    fn inbound_route_leaves_loopback_peers_alone() {
        // Loopback peers are tests / local tools; rewriting them to the
        // well-known port would aim them at the real local daemon.
        assert_eq!(
            inbound_route_update(None, sa("127.0.0.1:50000")),
            Some(sa("127.0.0.1:50000"))
        );
        assert_eq!(
            inbound_route_update(Some(sa("127.0.0.1:41000")), sa("127.0.0.1:50000")),
            None
        );
    }

    #[test]
    fn reconnect_candidates_fall_back_to_the_control_port() {
        let t = table("tdev_x", "192.168.1.7:56857");
        assert_eq!(
            reconnect_candidates(&t, "tdev_x"),
            vec![sa("192.168.1.7:56857"), sa("192.168.1.7:45717")]
        );
        let t = table("tdev_x", "10.144.144.10:45717");
        assert_eq!(
            reconnect_candidates(&t, "tdev_x"),
            vec![sa("10.144.144.10:45717")]
        );
        let t = table("tdev_x", "127.0.0.1:41000");
        assert_eq!(
            reconnect_candidates(&t, "tdev_x"),
            vec![sa("127.0.0.1:41000")]
        );
        assert!(reconnect_candidates(&t, "tdev_other").is_empty());
    }

    #[test]
    fn lan_promotion_lower_id_goes_first_higher_id_backs_off() {
        let a = DeviceId::from_id_pk(&[1u8; 32]);
        let b = DeviceId::from_id_pk(&[2u8; 32]);
        let (lo, hi) = if a.as_str() < b.as_str() {
            (a, b)
        } else {
            (b, a)
        };
        assert_eq!(lan_promotion_delay(&lo, &hi), Duration::ZERO);
        assert_eq!(lan_promotion_delay(&hi, &lo), LAN_PROMOTION_BACKOFF);
        assert!(LAN_PROMOTION_BACKOFF > Duration::from_millis(500));
    }

    #[test]
    fn lan_promotion_guard_admits_one_probe_per_peer() {
        let set = InflightSet::default();
        let p = DeviceId::from_id_pk(&[3u8; 32]);
        let q = DeviceId::from_id_pk(&[4u8; 32]);
        let g = set.try_begin(&p).expect("first probe admitted");
        assert!(
            set.try_begin(&p).is_none(),
            "second concurrent probe refused"
        );
        let _gq = set.try_begin(&q).expect("other peers unaffected");
        drop(g);
        assert!(
            set.try_begin(&p).is_some(),
            "slot frees when the probe ends"
        );
    }

    #[test]
    fn reconnect_backoff_resets_once_every_peer_is_live() {
        let mut b = ReconnectBackoff::default();
        for _ in 0..8 {
            b.on_round(1, false);
        }
        assert_eq!(b.delay(), tetherly_core::session::BACKOFF_MAX);
        // Peer came back through another path (inbound / LAN promotion):
        // nothing left to dial, so the next loss must start from 1s, not 60s.
        b.on_round(0, false);
        assert_eq!(b.delay(), Duration::from_secs(1));
    }

    #[test]
    fn reconnect_backoff_resets_on_success_and_wake() {
        let mut b = ReconnectBackoff::default();
        b.on_round(1, false);
        b.on_round(1, false);
        b.on_round(1, true);
        assert_eq!(b.delay(), Duration::from_secs(1));
        b.on_round(1, false);
        b.on_round(1, false);
        b.on_wake();
        assert_eq!(b.delay(), Duration::from_secs(1));
    }

    #[tokio::test]
    async fn connect_with_timeout_gives_up_on_a_black_holed_address() {
        // On macOS + EasyTier a SYN to a dead overlay port is dropped with no
        // RST and connect() hangs ~75s; model that as a connect that never
        // resolves (a real black hole is environment-dependent).
        let started = std::time::Instant::now();
        let res = bounded_connect(
            sa("10.144.144.10:45717"),
            Duration::from_millis(200),
            std::future::pending::<std::io::Result<()>>(),
        )
        .await;
        assert_eq!(res.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn bounded_retention_prunes_oldest_terminal_transfers() {
        let mut transfers = HashMap::new();
        let peer = DeviceId::from_id_pk(&[1u8; 32]);

        // 1 in-flight transfer
        transfers.insert(
            "active_1".to_string(),
            ActiveTransfer {
                transfer_id: "active_1".to_string(),
                peer: peer.clone(),
                direction: TransferDirection::Outbound,
                filename: "active.bin".to_string(),
                total: 1000,
                transferred: 500,
                speed_bps: 100,
                phase: TransferPhase::Transferring,
                error: None,
                started_ms: 100,
                updated_ms: 200,
                resume_offset: None,
                is_resumed: false,
                last_progress_emit_ms: 0,
            },
        );

        // Add MAX_TERMINAL_TRANSFERS + 20 terminal transfers with increasing timestamps
        for i in 0..(MAX_TERMINAL_TRANSFERS + 20) {
            let tid = format!("term_{i}");
            transfers.insert(
                tid.clone(),
                ActiveTransfer {
                    transfer_id: tid,
                    peer: peer.clone(),
                    direction: TransferDirection::Inbound,
                    filename: format!("file_{i}.bin"),
                    total: 100,
                    transferred: 100,
                    speed_bps: 0,
                    phase: if i % 2 == 0 {
                        TransferPhase::Completed
                    } else {
                        TransferPhase::Failed
                    },
                    error: None,
                    started_ms: (i as u64) * 10,
                    updated_ms: (i as u64) * 10 + 5,
                    resume_offset: None,
                    is_resumed: false,
                    last_progress_emit_ms: 0,
                },
            );
        }

        Node::prune_terminal_transfers_locked(&mut transfers);

        // The active transfer MUST NOT be pruned
        assert!(transfers.contains_key("active_1"));
        assert_eq!(
            transfers.get("active_1").unwrap().phase,
            TransferPhase::Transferring
        );

        // Terminal count must be exactly MAX_TERMINAL_TRANSFERS
        let terminal_count = transfers
            .values()
            .filter(|t| t.phase == TransferPhase::Completed || t.phase == TransferPhase::Failed)
            .count();
        assert_eq!(terminal_count, MAX_TERMINAL_TRANSFERS);

        // The 20 oldest terminal transfers (i = 0..20) must have been pruned
        for i in 0..20 {
            assert!(!transfers.contains_key(&format!("term_{i}")));
        }
        // Newer terminal transfers must be kept
        for i in 20..(MAX_TERMINAL_TRANSFERS + 20) {
            assert!(transfers.contains_key(&format!("term_{i}")));
        }
    }
}

fn parse_screen_port(caps: &[String]) -> Option<u16> {
    parse_port_cap(caps, "screenport=")
}

fn parse_port_cap(caps: &[String], prefix: &str) -> Option<u16> {
    caps.iter().find_map(|c| {
        c.strip_prefix(prefix)
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|p| *p != 0)
    })
}

/// Extract pure feature capability tokens from a capability list, filtering out port assignments.
pub fn extract_features(caps: &[String]) -> Vec<String> {
    let mut feats: Vec<String> = caps.iter().filter(|c| !c.contains('=')).cloned().collect();
    feats.sort();
    feats.dedup();
    feats
}

fn validate_cap_name(cap: &str) -> Result<(), CoreError> {
    let trimmed = cap.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(CoreError::InvalidPayload(
            "capability token must be between 1 and 32 characters".into(),
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(CoreError::InvalidPayload(
            "capability token contains invalid characters (allowed: [a-zA-Z0-9_-])".into(),
        ));
    }
    Ok(())
}

fn validate_tag(tag: &str) -> Result<String, CoreError> {
    let trimmed = tag.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidProfile("tag cannot be empty".to_string()));
    }
    if trimmed.len() > 32 {
        return Err(CoreError::InvalidProfile(
            "tag cannot exceed 32 characters".to_string(),
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CoreError::InvalidProfile(format!(
            "tag '{trimmed}' contains invalid characters; only ASCII alphanumeric, '-', and '_' are allowed"
        )));
    }
    Ok(trimmed)
}

fn validate_group(group: &str) -> Result<Option<String>, CoreError> {
    let trimmed = group.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 32 {
        return Err(CoreError::InvalidProfile(
            "group name cannot exceed 32 characters".to_string(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(CoreError::InvalidProfile(
            "group name contains invalid control characters".to_string(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_notes(notes: &str) -> Result<Option<String>, CoreError> {
    let trimmed = notes.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 256 {
        return Err(CoreError::InvalidProfile(
            "notes cannot exceed 256 characters".to_string(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Err(CoreError::InvalidProfile(
            "notes contain invalid control characters".to_string(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

impl Node {
    /// Snapshot of all `(ip, port)` listener sockets currently recorded as bound.
    pub(crate) fn bound_listen_addrs(&self) -> Vec<SocketAddr> {
        self.shared
            .bound_listen_addrs
            .lock()
            .expect("bound_listen_addrs")
            .iter()
            .copied()
            .collect()
    }

    /// Whether the node was started in loopback-only test mode.
    pub(crate) fn is_loopback_only(&self) -> bool {
        self.shared.cfg.loopback_only
    }

    /// Lifetime count of inbound input frames dropped by target monotonic seq check.
    pub(crate) fn input_rx_dropped_count(&self) -> u64 {
        self.shared
            .input_rx_dropped
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Snapshot of the currently tracked input tunnel session, if any.
    pub(crate) fn active_input_tunnel_session(&self) -> Option<ActiveInputTunnelSession> {
        self.shared
            .active_input_tunnel
            .lock()
            .expect("active_input_tunnel")
            .clone()
    }

    /// Count of known peers or peer IPs currently held in PIN/handshake lockout.
    pub(crate) fn active_lockouts_count(&self) -> usize {
        let mut peer_ids = std::collections::HashSet::new();
        let mut ips = std::collections::HashSet::new();
        for t in self.trusted() {
            peer_ids.insert(t.device_id);
        }
        for l in self.live_peers() {
            peer_ids.insert(l.device_id);
            ips.insert(l.addr.ip());
        }
        for d in self.discovered_peers().peers {
            if let Ok(did) = DeviceId::parse(&d.device_id) {
                peer_ids.insert(did);
            }
            for a in d.addrs {
                if let Ok(ip) = a.parse::<std::net::IpAddr>() {
                    ips.insert(ip);
                }
            }
        }
        for b in self.blocked_peers_report().peers {
            if let Ok(did) = DeviceId::parse(&b.device_id) {
                peer_ids.insert(did);
            }
        }
        let now_ms = self.shared.clock.unix_ms();
        let lockout = self.shared.lockout.lock().expect("lockout");
        let locked_peers = peer_ids
            .iter()
            .filter(|id| lockout.check(Some(id), None, now_ms))
            .count();
        let locked_ips = ips
            .iter()
            .filter(|ip| lockout.check(None, Some(**ip), now_ms))
            .count();
        locked_peers + locked_ips
    }
}

#[cfg(test)]
mod domain_tests;
#[cfg(test)]
pub(crate) use domain_tests::*;

#[cfg(test)]
mod hardening_tests {
    use super::*;

    #[tokio::test]
    async fn handshake_admission_cap_bounds_concurrent_connections_at_128() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("hs-admission-cap");
        assert_eq!(
            node.shared.handshake_admission.available_permits(),
            HANDSHAKE_ADMISSION_LIMIT
        );
        let mut held = Vec::with_capacity(HANDSHAKE_ADMISSION_LIMIT);
        for _ in 0..HANDSHAKE_ADMISSION_LIMIT {
            held.push(
                node.shared
                    .handshake_admission
                    .clone()
                    .try_acquire_owned()
                    .expect("permit within 128 budget"),
            );
        }
        assert!(
            node.shared
                .handshake_admission
                .clone()
                .try_acquire_owned()
                .is_err(),
            "129th connection must fast-drop via try_acquire_owned"
        );
        drop(held);
        assert_eq!(
            node.shared.handshake_admission.available_permits(),
            HANDSHAKE_ADMISSION_LIMIT
        );
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn record_quality_metric_offloads_math_to_blocking_pool() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("quality-metric-offload");
        {
            let mut cfg = node.shared.screen_quality_metric_config.write().unwrap();
            cfg.enabled = true;
            cfg.sample_interval = 1;
        }
        let rect = tetherly_core::ScreenRect::new(0, 0, 8, 8).unwrap();
        let f1 = tetherly_core::ScreenFrame::raw(
            1,
            rect,
            tetherly_core::PixelFormat::Bgra8,
            vec![10u8; 8 * 8 * 4],
        )
        .unwrap();
        let f2 = tetherly_core::ScreenFrame::raw(
            2,
            rect,
            tetherly_core::PixelFormat::Bgra8,
            vec![20u8; 8 * 8 * 4],
        )
        .unwrap();
        node.shared.record_quality_metric(&f1);
        node.shared.record_quality_metric(&f2);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if node
                    .shared
                    .screen_quality_metric_state
                    .read()
                    .unwrap()
                    .evaluated_frames
                    >= 1
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("offloaded metric evaluation must finish cleanly");
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
