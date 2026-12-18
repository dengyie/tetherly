// SPDX-License-Identifier: Apache-2.0 OR MIT
//! The Android client: dial the desktop's 45717 control port, pair with the
//! 8-digit PIN (first run) or resume the Noise IK session (afterwards), then
//! multiplex notifications, clipboard, capability updates, and remote session
//! signaling over an event-driven `tokio::select!` loop.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tetherly_core::frame::{
    decode_unix_ms, ping, pong, CapsUpdate, ClipSet, FileDecision, FileDone, FileMeta, FileOffer,
    InnerFrame, NotifyReply, ResourceHandoffFrame, FILE_REVERSE_PULL_MAGIC, FILE_STREAM_CAP,
    HANDOFF_TITLE_MAX, TYPE_CAPS_UPDATE, TYPE_CLIP_SET, TYPE_FILE_ACCEPT, TYPE_FILE_DONE,
    TYPE_FILE_OFFER, TYPE_FILE_REJECT, TYPE_LOCATE_REQUEST, TYPE_LOCATE_STOP, TYPE_MEDIA_STATE,
    TYPE_NOTIFY_REPLY, TYPE_PING, TYPE_PONG, TYPE_REMOTE_SESSION_CLOSE,
    TYPE_REMOTE_SESSION_REQUEST, TYPE_REMOTE_SESSION_RESP, TYPE_RESOURCE_HANDOFF,
};
use tetherly_core::handoff::ResourceHandoffValidator;
use tetherly_core::input_tunnel::{InputTunnelHeartbeatFrame, InputTunnelValidator};
use tetherly_core::liveness::Liveness;
use tetherly_core::locate::{LocateRequestFrame, LocateStopFrame};
use tetherly_core::media::{MediaCommand, MediaCommandFrame, MediaStateFrame};
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::{
    hex_lower, DeviceId, IncrementalSha256, NotifyPush, RemoteSessionCloseFrame,
    RemoteSessionDirection, RemoteSessionRequestFrame, RemoteSessionRespFrame, TcpLimiter,
    FILE_MAX, FILE_TOKEN_TTL_MS, SCREEN_AUDIO_CAP,
};
use tetherly_crypto::identity::Identity;
use tetherly_crypto::{counter_nonce, file_token, FileCipher};
use tetherly_net::filechan::{
    read_header_with_timeout, recv_chunks_to_sink, recv_digest_trailer, send_digest_trailer,
    send_stream_from_with_progress, CHUNK, FILE_CHUNK_TIMEOUT, FILE_HEADER_TIMEOUT,
};
use tetherly_net::relay::{relay_dial, RelayChannel, RelayStream};
use tetherly_net::session::{
    dial_session, ActiveSession, SessionConfig, CONTROL_PORT, FILE_PORT, HANDSHAKE_TIMEOUT,
    INPUT_PORT, SCREEN_PORT,
};
use tetherly_net::NetError;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tracing::{info, warn};

use crate::store::{
    load_or_create_identity, load_trust, save_trust, update_host_connection, StoreError,
};

/// Bidirectional phone capabilities advertised in `Hello`.
const PHONE_CAPS: &[&str] = &[
    "notify",
    "clip",
    "file",
    "screen",
    "screencodecs=h264",
    "screendisplays=1",
    SCREEN_AUDIO_CAP,
    "input",
    "inputunits=10000",
    "inputunicode=1",
    "inputtouch=1",
    "mobileactions=1",
    "reverse_mirror=1",
    "handoff",
    "media",
    "locate",
];

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MULTI_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(5);
const LAN_PROMOTE_INTERVAL: Duration = Duration::from_secs(20);
const LAN_PROMOTE_CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
const MAX_LAN_PROMOTE_IPS: usize = 32;
const INBOX_MAX_LEN: usize = 256;
const OUTBOUND_QUEUE_CAP: usize = 256;
const REMOTE_SIGNAL_CAP: usize = 32;
const PENDING_FILE_MAX: usize = 64;
const MAX_CONCURRENT_FILE_RX: usize = 8;
const MAX_CONCURRENT_FILE_TX: usize = 4;
const MAX_TRACKED_FILE_TRANSFERS: usize = 64;
const HANDOFF_QUEUE_MAX: usize = 32;
const LOCATE_EVENT_QUEUE_MAX: usize = 16;
const OUTBOUND_FILE_DONE_TIMEOUT: Duration = Duration::from_secs(30);
const INPUT_TUNNEL_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const MAX_RTT_SAMPLE_MS: u64 = 60_000;
const DEFAULT_MEDIA_VOLUME_PCT: u8 = 50;
const MEDIA_VOLUME_STEP_PCT: u8 = 10;

static NEXT_OUTBOUND_TRANSFER_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_CONTROL_CMD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Compute bounded round-trip time from echoed ping `sent_ms` and current `now_ms`.
/// Guards against zero timestamps, backwards clock skew, and stale outliers.
fn compute_rtt_ms(sent_ms: u64, now_ms: u64) -> Option<i64> {
    if sent_ms == 0 || now_ms < sent_ms {
        return None;
    }
    let delta = now_ms - sent_ms;
    if delta > MAX_RTT_SAMPLE_MS {
        return None;
    }
    Some(delta as i64)
}

/// Metadata of one completed inbound file/APK written to `<data_dir>/inbox/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedFile {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_apk: bool,
}

impl ReceivedFile {
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "path": self.path,
            "size": self.size,
            "is_apk": self.is_apk,
        })
    }
}

/// Active or recent inbound/outbound file transfer progress/state snapshot.
#[derive(Debug, Clone)]
pub struct FileTransferStatus {
    pub transfer_id: String,
    pub direction: String,
    pub file_name: String,
    pub bytes_received: u64,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub state: String,
    pub error: Option<String>,
    cancel_flag: Arc<AtomicBool>,
    cancel_notify: Arc<tokio::sync::Notify>,
}

impl FileTransferStatus {
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "transfer_id": self.transfer_id,
            "direction": self.direction,
            "file_name": self.file_name,
            "bytes_received": self.bytes_received,
            "bytes_transferred": self.bytes_transferred,
            "total_bytes": self.total_bytes,
            "state": self.state,
            "error": self.error,
        })
    }
}

/// Canonical JSON formatter for `tetherly_send_file` / `nativeSendFile`.
pub(crate) fn send_file_result_to_json(res: Result<String, String>) -> String {
    match res {
        Ok(tid) => serde_json::json!({
            "ok": true,
            "transfer_id": tid,
            "error": "",
        })
        .to_string(),
        Err(err) => serde_json::json!({
            "ok": false,
            "transfer_id": "",
            "error": err,
        })
        .to_string(),
    }
}

#[derive(Clone)]
struct FileTransferContext {
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    file_transfers: Arc<Mutex<VecDeque<FileTransferStatus>>>,
    outbound_tx: mpsc::Sender<InnerFrame>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<tokio::sync::Notify>,
    rx_sem: Arc<Semaphore>,
}

#[derive(Clone)]
struct PendingFileOffer {
    file_name: String,
    size: u64,
    expected_sha256: String,
    token: [u8; 32],
    inbox_dir: PathBuf,
    sha256_trailer: bool,
    created_at: Instant,
    cancel_flag: Arc<AtomicBool>,
    cancel_notify: Arc<tokio::sync::Notify>,
}

/// Inbound Desktop -> Mobile URL/resource handoff queued for the native host UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffEvent {
    pub id: String,
    pub url: String,
    pub title: String,
    pub auto_open: bool,
    pub received_ms: u64,
}

impl HandoffEvent {
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "url": self.url,
            "title": self.title,
            "auto_open": self.auto_open,
            "received_ms": self.received_ms,
        })
    }
}

/// Inbound Desktop -> Mobile locate request/stop event queued for the native host UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocateEvent {
    Start {
        request_id: String,
        duration_secs: u16,
        override_silent: bool,
        message: String,
        received_ms: u64,
    },
    Stop {
        request_id: String,
        received_ms: u64,
    },
}

impl LocateEvent {
    pub fn to_json_value(&self) -> serde_json::Value {
        match self {
            LocateEvent::Start {
                request_id,
                duration_secs,
                override_silent,
                message,
                received_ms,
            } => serde_json::json!({
                "kind": "start",
                "request_id": request_id,
                "duration_secs": duration_secs,
                "override_silent": override_silent,
                "message": message,
                "received_ms": received_ms,
            }),
            LocateEvent::Stop {
                request_id,
                received_ms,
            } => serde_json::json!({
                "kind": "stop",
                "request_id": request_id,
                "received_ms": received_ms,
            }),
        }
    }
}

fn media_state_to_json_value(st: &MediaStateFrame, updated_ms: u64) -> serde_json::Value {
    serde_json::json!({
        "player_id": st.player_id,
        "title": st.title,
        "artist": st.artist,
        "album": st.album,
        "state": st.state.as_str(),
        "position_ms": st.position_ms,
        "duration_ms": st.duration_ms,
        "volume_percent": st.volume_percent.min(100),
        "muted": st.muted,
        "can_play_pause": st.can_play || st.can_pause,
        "can_next": st.can_go_next,
        "can_previous": st.can_go_previous,
        "can_seek": st.can_seek,
        "updated_ms": updated_ms,
    })
}

/// RAII guard keeping an active RD / Mirror session registered for 2s `TYPE_INPUT_TUNNEL_HEARTBEAT`.
pub(crate) struct RemoteSessionGuard {
    session_id: String,
    active_sessions: Arc<Mutex<Vec<String>>>,
}

impl Drop for RemoteSessionGuard {
    fn drop(&mut self) {
        let mut guard = self
            .active_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|sid| sid != &self.session_id);
    }
}

#[derive(Clone)]
struct PendingOutboundFile {
    path: PathBuf,
    size: u64,
    digest_bytes: [u8; 32],
    sha256_trailer: bool,
    created_at: Instant,
    cancel_flag: Arc<AtomicBool>,
    cancel_notify: Arc<tokio::sync::Notify>,
}

/// Optional blind-relay failover target (`TRLY1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayTarget {
    pub relay_addr: String,
    pub target_device_id: Option<String>,
    pub relay_token: Option<String>,
}

/// Active transport route for the current control session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveRoute {
    Direct(SocketAddr),
    Relayed {
        relay_addr: String,
        target_device_id: String,
        relay_token: Option<String>,
    },
}

fn classify_route_kind(route: Option<&ActiveRoute>) -> String {
    match route {
        None => String::new(),
        Some(ActiveRoute::Relayed { .. }) => "Relay".to_string(),
        Some(ActiveRoute::Direct(sa)) => match sa.ip() {
            IpAddr::V4(v4) => {
                let [a, b, c, _] = v4.octets();
                if (a == 10 && b == 144 && c == 144)
                    || (a == 10 && b == 126)
                    || (a == 100 && (64..=127).contains(&b))
                {
                    "EasyTier".to_string()
                } else {
                    "LAN".to_string()
                }
            }
            IpAddr::V6(_) => "LAN".to_string(),
        },
    }
}

/// Connection state, mirrored to the UI. Codes are stable across the JNI edge.
pub const STATE_IDLE: i32 = 0;
pub const STATE_CONNECTING: i32 = 1;
pub const STATE_CONNECTED: i32 = 2;
pub const STATE_ERROR: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerPorts {
    pub screen_port: u16,
    pub input_port: u16,
    pub file_port: u16,
}

impl Default for PeerPorts {
    fn default() -> Self {
        Self {
            screen_port: SCREEN_PORT,
            input_port: INPUT_PORT,
            file_port: FILE_PORT,
        }
    }
}

#[derive(Debug, Clone)]
enum Inner {
    Idle,
    Connecting,
    Connected(DeviceId),
    Error(String),
}

impl Inner {
    fn code(&self) -> i32 {
        match self {
            Inner::Idle => STATE_IDLE,
            Inner::Connecting => STATE_CONNECTING,
            Inner::Connected(_) => STATE_CONNECTED,
            Inner::Error(_) => STATE_ERROR,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// A running (or reconnecting) Android session. Cheap to clone and safe to
/// call from any thread: the JNI layer keeps one and the listener enqueues.
#[derive(Clone)]
pub struct SessionHandle {
    outbound_tx: mpsc::Sender<InnerFrame>,
    /// Inbound quick replies from the desktop, drained by the JNI layer so the
    /// Kotlin service can fire the notification's reply action.
    inbox: Arc<Mutex<Vec<NotifyReply>>>,
    /// Inbound clipboard text from the desktop (never logged).
    clips: Arc<Mutex<Vec<String>>>,
    clip_seq: Arc<AtomicU64>,
    /// Completed inbound files/APKs waiting for UI notification/install.
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    /// Active & recent inbound/outbound file transfer progress/error/cancel statuses.
    file_transfers: Arc<Mutex<VecDeque<FileTransferStatus>>>,
    /// Pending accepted inbound file offers waiting on the data channel.
    pending_files: Arc<Mutex<HashMap<String, PendingFileOffer>>>,
    /// Pending outbound file offers waiting for peer decision (`FileAccept`/`FileReject`).
    pending_out: Arc<Mutex<HashMap<String, PendingOutboundFile>>>,
    /// Bounds concurrent outbound SHA-256 hashing and `TFL2` upload streams.
    file_tx_sem: Arc<Semaphore>,
    /// Inbound Desktop -> Mobile URL handoffs waiting to be drained.
    handoffs: Arc<Mutex<VecDeque<HandoffEvent>>>,
    /// Latest sanitized Desktop -> Mobile media playback snapshot.
    latest_media_state: Arc<Mutex<Option<(MediaStateFrame, u64)>>>,
    /// Inbound Desktop -> Mobile locate request/stop events waiting to be drained.
    locate_events: Arc<Mutex<VecDeque<LocateEvent>>>,
    /// Active RD / PushMirror / PullMirror session IDs receiving 2s `TYPE_INPUT_TUNNEL_HEARTBEAT`.
    active_remote_sessions: Arc<Mutex<Vec<String>>>,
    /// Inbound desktop-initiated `PullMirror` requests.
    pull_mirror_requests: Arc<Mutex<Vec<RemoteSessionRequestFrame>>>,
    /// Pending `RemoteSessionRespFrame`s indexed by `session_id`.
    remote_resps: Arc<Mutex<VecDeque<RemoteSessionRespFrame>>>,
    remote_resp_notify: Arc<tokio::sync::Notify>,
    /// Session IDs closed by peer via `RemoteSessionCloseFrame`.
    remote_closes: Arc<Mutex<VecDeque<String>>>,
    remote_close_notify: Arc<tokio::sync::Notify>,
    state: Arc<Mutex<Inner>>,
    active_addr: Arc<Mutex<Option<SocketAddr>>>,
    active_route: Arc<Mutex<Option<ActiveRoute>>>,
    peer_ports: Arc<Mutex<PeerPorts>>,
    peer_caps: Arc<Mutex<Vec<String>>>,
    peer_platform: Arc<Mutex<Option<String>>>,
    rtt_ms: Arc<AtomicI64>,
    control_epoch: Arc<AtomicU64>,
    session_drop_notify: Arc<tokio::sync::Notify>,
    subchannel_epoch: Arc<AtomicU64>,
    subchannel_reset_notify: Arc<tokio::sync::Notify>,
    media_volume_pct: Arc<AtomicU8>,
    network_changed: Arc<AtomicBool>,
    network_notify: Arc<tokio::sync::Notify>,
    promote_notify: Arc<tokio::sync::Notify>,
    identity: Arc<Identity>,
    trust: Arc<Mutex<MemoryTrustStore>>,
    device_name: Arc<String>,
    platform: Arc<String>,
    runtime: tokio::runtime::Handle,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<tokio::sync::Notify>,
}

impl SessionHandle {
    /// Queue a notification. Returns false when no session is connected so the
    /// caller can log honestly instead of pretending it was delivered.
    pub fn notify(&self, push: NotifyPush) -> bool {
        let Ok(frame) = push.to_frame() else {
            return false;
        };
        self.send_control_frame(frame)
    }

    /// Queue a clipboard text update to the connected peer. Never logs `text`.
    pub fn send_clip(&self, text: String) -> bool {
        let seq = self.clip_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let Ok(clip) = ClipSet::text(seq, text) else {
            return false;
        };
        let Ok(frame) = clip.to_frame() else {
            return false;
        };
        self.send_control_frame(frame)
    }

    /// Send a URL/resource handoff request (`http://` or `https://` only) to the connected peer.
    pub fn send_handoff(&self, url: &str, title: Option<&str>) -> bool {
        let trimmed = url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with("http://") && !lower.starts_with("https://") {
            return false;
        }
        let Ok(sanitized) = ResourceHandoffValidator::validate(trimmed, None) else {
            return false;
        };
        let clean_title = sanitize_handoff_title(title.unwrap_or(""));
        let now_ms = SystemClock.unix_ms();
        let seq = NEXT_CONTROL_CMD_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("ho_{now_ms}_{seq}");
        let Ok(handoff) = ResourceHandoffFrame::new(id, sanitized.url, clean_title, true, now_ms)
        else {
            return false;
        };
        let Ok(frame) = handoff.to_frame() else {
            return false;
        };
        self.send_control_frame(frame)
    }

    /// Send a remote media playback/volume control command to the connected peer.
    pub fn send_media_command(&self, command: &str) -> bool {
        let cmd = match command.trim().to_ascii_lowercase().as_str() {
            "play" => MediaCommand::Play,
            "pause" => MediaCommand::Pause,
            "play_pause" | "playpause" => MediaCommand::PlayPause,
            "stop" => MediaCommand::Stop,
            "next" => MediaCommand::Next,
            "previous" | "prev" => MediaCommand::Previous,
            "mute" | "toggle_mute" => MediaCommand::ToggleMute,
            "volume_up" | "vol_up" => MediaCommand::SetVolume {
                volume_percent: step_media_volume(
                    &self.media_volume_pct,
                    i16::from(MEDIA_VOLUME_STEP_PCT),
                ),
            },
            "volume_down" | "vol_down" => MediaCommand::SetVolume {
                volume_percent: step_media_volume(
                    &self.media_volume_pct,
                    -i16::from(MEDIA_VOLUME_STEP_PCT),
                ),
            },
            _ => return false,
        };
        let now_ms = SystemClock.unix_ms();
        let seq = NEXT_CONTROL_CMD_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("mc_{now_ms}_{seq}");
        let Ok(frame) = MediaCommandFrame::new(id, cmd, None, now_ms).and_then(|f| f.to_frame())
        else {
            return false;
        };
        self.send_control_frame(frame)
    }

    /// Initiate an outbound Mobile -> Desktop file transfer for `path`.
    /// Computes streaming SHA-256 off-thread via `spawn_blocking`, sends `TYPE_FILE_OFFER`,
    /// and streams encrypted `TFL2` chunks once the peer replies `TYPE_FILE_ACCEPT`.
    pub fn send_file(&self, path: &Path, display_name: Option<&str>) -> Result<String, String> {
        if self.stop.load(Ordering::Acquire)
            || self.connected_peer().is_none()
            || self.active_route().is_none()
        {
            return Err("no active control session".to_string());
        }
        let meta = std::fs::metadata(path).map_err(|e| format!("open file metadata: {e}"))?;
        if !meta.is_file() {
            return Err("path is not a regular file".to_string());
        }
        let size = meta.len();
        if size > FILE_MAX {
            return Err(format!("file exceeds max size ({FILE_MAX} bytes)"));
        }

        let raw_name = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "file.bin".to_string());
        let file_name = sanitize_inbound_filename(&raw_name);
        let tid = allocate_outbound_transfer_id(self.identity.device_id().as_str(), &file_name);
        let (cancel_flag, cancel_notify) =
            register_outbound_file_transfer(&self.file_transfers, &tid, &file_name, size);

        let path_owned = path.to_path_buf();
        let tid_bg = tid.clone();
        let file_transfers_bg = self.file_transfers.clone();
        let pending_out_bg = self.pending_out.clone();
        let file_tx_sem_bg = self.file_tx_sem.clone();
        let outbound_tx_bg = self.outbound_tx.clone();
        let peer_caps_bg = self.peer_caps.clone();
        let state_bg = self.state.clone();
        let stop_bg = self.stop.clone();
        let stop_notify_bg = self.stop_notify.clone();
        let epoch_ref_bg = self.control_epoch.clone();
        let drop_notify_bg = self.session_drop_notify.clone();
        let created_epoch = self.control_epoch();
        let cf_bg = cancel_flag.clone();
        let cn_bg = cancel_notify.clone();

        self.runtime.spawn(async move {
            let hash_permit = {
                let cf_wait = cn_bg.notified();
                tokio::pin!(cf_wait);
                cf_wait.as_mut().enable();
                if cf_bg.load(Ordering::Acquire) {
                    finish_transfer_error_or_cancelled(
                        &file_transfers_bg,
                        &tid_bg,
                        &cf_bg,
                        "transfer cancelled",
                    );
                    return;
                }
                if stop_bg.load(Ordering::Acquire) {
                    finish_transfer_error_or_cancelled(
                        &file_transfers_bg,
                        &tid_bg,
                        &cf_bg,
                        "detached",
                    );
                    return;
                }
                tokio::select! {
                    biased;
                    _ = &mut cf_wait => {
                        finish_transfer_error_or_cancelled(&file_transfers_bg, &tid_bg, &cf_bg, "transfer cancelled");
                        return;
                    }
                    _ = wait_stop(&stop_bg, &stop_notify_bg) => {
                        finish_transfer_error_or_cancelled(&file_transfers_bg, &tid_bg, &cf_bg, "detached");
                        return;
                    }
                    _ = wait_session_drop(&epoch_ref_bg, created_epoch, &drop_notify_bg) => {
                        finish_transfer_error_or_cancelled(&file_transfers_bg, &tid_bg, &cf_bg, "session disconnected");
                        return;
                    }
                    p = file_tx_sem_bg.acquire_owned() => match p {
                        Ok(p) => p,
                        Err(_) => {
                            finish_transfer_error_or_cancelled(&file_transfers_bg, &tid_bg, &cf_bg, "tx semaphore closed");
                            return;
                        }
                    }
                }
            };

            let cf_hash = cf_bg.clone();
            let stop_hash = stop_bg.clone();
            let hash_path = path_owned.clone();
            let hash_res = tokio::task::spawn_blocking(move || {
                let _permit = hash_permit;
                use std::io::Read;
                let mut f = std::fs::File::open(&hash_path).map_err(|e| e.to_string())?;
                let mut hasher = IncrementalSha256::new();
                let mut buf = vec![0u8; CHUNK];
                loop {
                    if cf_hash.load(Ordering::Acquire) {
                        return Err("transfer cancelled".to_string());
                    }
                    if stop_hash.load(Ordering::Acquire) {
                        return Err("detached".to_string());
                    }
                    let n = f.read(&mut buf).map_err(|e| e.to_string())?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                }
                Ok::<[u8; 32], String>(hasher.finalize_bytes())
            })
            .await
            .map_err(|e| format!("hash task panicked: {e}"))
            .and_then(|inner| inner);

            let digest_bytes = match hash_res {
                Ok(d) => d,
                Err(e) => {
                    finish_transfer_error_or_cancelled(&file_transfers_bg, &tid_bg, &cf_bg, &e);
                    return;
                }
            };

            if cf_bg.load(Ordering::Acquire) {
                mark_file_transfer_cancelled(&file_transfers_bg, &tid_bg);
                return;
            }
            let still_connected = matches!(
                *state_bg.lock().unwrap_or_else(|e| e.into_inner()),
                Inner::Connected(_)
            );
            if stop_bg.load(Ordering::Acquire)
                || !still_connected
                || epoch_ref_bg.load(Ordering::Acquire) != created_epoch
            {
                finish_transfer_error_or_cancelled(
                    &file_transfers_bg,
                    &tid_bg,
                    &cf_bg,
                    "session disconnected",
                );
                return;
            }

            let sha256_trailer = {
                let caps = peer_caps_bg.lock().unwrap_or_else(|e| e.into_inner());
                caps.iter()
                    .any(|c| c == FILE_STREAM_CAP || c == "file_stream")
            };
            let offer_sha = hex_lower(&digest_bytes);
            let pending_entry = PendingOutboundFile {
                path: path_owned,
                size,
                digest_bytes,
                sha256_trailer,
                created_at: Instant::now(),
                cancel_flag: cf_bg.clone(),
                cancel_notify: cn_bg.clone(),
            };
            {
                let mut guard = pending_out_bg.lock().unwrap_or_else(|e| e.into_inner());
                while guard.len() >= PENDING_FILE_MAX {
                    if let Some(evicted_key) = guard
                        .iter()
                        .min_by_key(|(_, v)| v.created_at)
                        .map(|(k, _)| k.clone())
                    {
                        if let Some(evicted) = guard.remove(&evicted_key) {
                            evicted.cancel_notify.notify_waiters();
                            finish_transfer_error_or_cancelled(
                                &file_transfers_bg,
                                &evicted_key,
                                &evicted.cancel_flag,
                                "outbound offer evicted",
                            );
                        }
                    } else {
                        break;
                    }
                }
                guard.insert(tid_bg.clone(), pending_entry);
            }

            let offer = FileOffer {
                transfer_id: tid_bg.clone(),
                files: vec![FileMeta {
                    name: file_name,
                    size,
                    sha256: offer_sha,
                    bundle: None,
                    sha256_trailer,
                }],
            };
            let Ok(frame) = offer.to_frame() else {
                pending_out_bg
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&tid_bg);
                finish_transfer_error_or_cancelled(
                    &file_transfers_bg,
                    &tid_bg,
                    &cf_bg,
                    "encode file offer failed",
                );
                return;
            };
            if outbound_tx_bg.try_send(frame).is_err() {
                pending_out_bg
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&tid_bg);
                finish_transfer_error_or_cancelled(
                    &file_transfers_bg,
                    &tid_bg,
                    &cf_bg,
                    "outbound control queue full",
                );
            }
        });

        Ok(tid)
    }

    /// Queue any control-plane frame onto the active 45717 session.
    pub fn send_control_frame(&self, frame: InnerFrame) -> bool {
        if !matches!(
            *self.state.lock().unwrap_or_else(|e| e.into_inner()),
            Inner::Connected(_)
        ) {
            return false;
        }
        self.outbound_tx.try_send(frame).is_ok()
    }

    /// Take every reply received since the last call. Single-use: a reply is
    /// handed out once so the phone never fires the same quick-reply twice.
    pub fn take_replies(&self) -> Vec<NotifyReply> {
        std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Drain inbound clipboard text items received since the last call.
    pub fn take_clips(&self) -> Vec<String> {
        std::mem::take(&mut *self.clips.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Drain completed inbound files/APKs received since the last call.
    pub fn take_received_files(&self) -> Vec<ReceivedFile> {
        self.received_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }

    /// Drain completed inbound files/APKs as JSON array, or `""` when empty.
    pub fn take_received_files_json(&self) -> String {
        let files = self.take_received_files();
        if files.is_empty() {
            String::new()
        } else {
            let arr: Vec<serde_json::Value> =
                files.iter().map(ReceivedFile::to_json_value).collect();
            serde_json::to_string(&arr).unwrap_or_default()
        }
    }

    /// Drain inbound Desktop -> Mobile URL handoffs as a JSON array (`"[]"` when empty).
    pub fn take_handoffs_json(&self) -> String {
        let items: Vec<HandoffEvent> = {
            let mut guard = self.handoffs.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain(..).collect()
        };
        if items.is_empty() {
            "[]".to_string()
        } else {
            let arr: Vec<serde_json::Value> =
                items.iter().map(HandoffEvent::to_json_value).collect();
            serde_json::to_string(&arr).unwrap_or_else(|_| "[]".to_string())
        }
    }

    /// Return the latest sanitized Desktop -> Mobile media playback snapshot as JSON, or `""` when unavailable.
    pub fn media_state_json(&self) -> String {
        let guard = self
            .latest_media_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some((st, updated_ms)) => media_state_to_json_value(st, *updated_ms).to_string(),
            None => String::new(),
        }
    }

    /// Drain inbound Desktop -> Mobile locate request/stop events as a JSON array (`"[]"` when empty).
    pub fn take_locate_events_json(&self) -> String {
        let items: Vec<LocateEvent> = {
            let mut guard = self.locate_events.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain(..).collect()
        };
        if items.is_empty() {
            "[]".to_string()
        } else {
            let arr: Vec<serde_json::Value> =
                items.iter().map(LocateEvent::to_json_value).collect();
            serde_json::to_string(&arr).unwrap_or_else(|_| "[]".to_string())
        }
    }

    /// Register an active RD / Mirror session ID so the control worker emits
    /// `TYPE_INPUT_TUNNEL_HEARTBEAT` every 2s until the returned guard is dropped.
    pub(crate) fn enter_remote_session(&self, session_id: &str) -> RemoteSessionGuard {
        let sid = session_id.to_string();
        {
            let mut guard = self
                .active_remote_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !guard.iter().any(|existing| existing == &sid) {
                guard.push(sid.clone());
            }
        }
        RemoteSessionGuard {
            session_id: sid,
            active_sessions: self.active_remote_sessions.clone(),
        }
    }

    /// Snapshot active & recent inbound and outbound file transfers as JSON array (`"[]"` when empty).
    pub fn file_transfers_json(&self) -> String {
        let guard = self
            .file_transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let arr: Vec<serde_json::Value> = guard
            .iter()
            .map(FileTransferStatus::to_json_value)
            .collect();
        serde_json::to_string(&arr).unwrap_or_else(|_| "[]".to_string())
    }

    /// Cancel an active inbound or outbound file transfer by `transfer_id` and remove incomplete state.
    pub fn cancel_file_transfer(&self, transfer_id: &str) -> bool {
        let tid = transfer_id.trim();
        if tid.is_empty() {
            return false;
        }
        let cancelled = {
            let mut guard = self
                .file_transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(entry) = guard
                .iter_mut()
                .find(|t| t.transfer_id == tid && (t.state == "receiving" || t.state == "sending"))
            else {
                return false;
            };
            entry.cancel_flag.store(true, Ordering::Release);
            entry.cancel_notify.notify_waiters();
            entry.state = "cancelled".to_string();
            entry.error = None;
            true
        };
        if cancelled {
            self.pending_files
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(tid);
            self.pending_out
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(tid);
            if let Ok(rej) = (FileDecision {
                transfer_id: tid.to_string(),
                resume_from: None,
                reverse_pull: false,
            })
            .reject_frame()
            {
                let _ = self.send_control_frame(rej);
            }
            true
        } else {
            false
        }
    }

    /// Drain desktop-initiated `PullMirror` requests received since the last call.
    pub fn take_pull_mirror_requests(&self) -> Vec<RemoteSessionRequestFrame> {
        std::mem::take(
            &mut *self
                .pull_mirror_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    /// Reject a desktop-initiated `PullMirror` request by sending `RemoteSessionRespFrame(accepted = false)`.
    pub fn reject_pull_mirror(&self, session_id: &str, reason: &str) -> bool {
        let Ok(sid) = InputTunnelValidator::validate_session_id(session_id) else {
            return false;
        };
        let clean_reason = if reason.trim().is_empty() {
            "rejected".to_string()
        } else {
            InputTunnelValidator::sanitize_reason(reason)
        };
        let resp = RemoteSessionRespFrame {
            session_id: sid,
            accepted: false,
            reject_reason: Some(clean_reason),
            screen_width: 0,
            screen_height: 0,
            keymap_profile: None,
            timestamp_ms: SystemClock.unix_ms(),
        };
        let Ok(frame) = resp.to_frame() else {
            return false;
        };
        self.send_control_frame(frame)
    }

    /// Wait up to `timeout` for a `RemoteSessionRespFrame` matching `session_id`.
    pub async fn wait_remote_resp(
        &self,
        session_id: &str,
        timeout: Duration,
    ) -> Option<RemoteSessionRespFrame> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.remote_resp_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut resps = self.remote_resps.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pos) = resps.iter().position(|r| r.session_id == session_id) {
                    return resps.remove(pos);
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            if tokio::time::timeout(deadline - now, notified)
                .await
                .is_err()
            {
                let mut resps = self.remote_resps.lock().unwrap_or_else(|e| e.into_inner());
                return resps
                    .iter()
                    .position(|r| r.session_id == session_id)
                    .and_then(|pos| resps.remove(pos));
            }
        }
    }

    pub(crate) fn take_remote_close(&self, session_id: &str) -> bool {
        let mut closes = self.remote_closes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = closes.iter().position(|id| id == session_id) {
            closes.remove(pos);
            true
        } else {
            false
        }
    }

    pub(crate) fn remote_close_notify(&self) -> Arc<tokio::sync::Notify> {
        self.remote_close_notify.clone()
    }

    pub fn state_code(&self) -> i32 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).code()
    }

    pub fn connected_peer(&self) -> Option<DeviceId> {
        match &*self.state.lock().unwrap_or_else(|e| e.into_inner()) {
            Inner::Connected(id) => Some(id.clone()),
            _ => None,
        }
    }

    pub fn last_error(&self) -> Option<String> {
        match &*self.state.lock().unwrap_or_else(|e| e.into_inner()) {
            Inner::Error(e) => Some(e.clone()),
            _ => None,
        }
    }

    pub fn active_addr(&self) -> Option<SocketAddr> {
        *self.active_addr.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn active_route(&self) -> Option<ActiveRoute> {
        self.active_route
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Route kind for UI display: `"LAN"`, `"EasyTier"`, `"Relay"`, or `""`.
    pub fn route_kind(&self) -> String {
        let guard = self.active_route.lock().unwrap_or_else(|e| e.into_inner());
        classify_route_kind(guard.as_ref())
    }

    /// Active socket/relay endpoint string for UI display, or `""` when disconnected.
    pub fn active_endpoint(&self) -> String {
        match &*self.active_route.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(ActiveRoute::Direct(sa)) => sa.to_string(),
            Some(ActiveRoute::Relayed { relay_addr, .. }) => relay_addr.clone(),
            None => String::new(),
        }
    }

    /// Open a subchannel TCP stream (`Screen` / `Input` / `File`) over the active route
    /// (direct TCP to `ip:port`, or `TRLY1` relay dial when relayed).
    pub async fn open_subchannel_stream(
        &self,
        channel: RelayChannel,
        port: u16,
        timeout: Duration,
    ) -> Result<(RelayStream, SocketAddr), String> {
        let route = self
            .active_route()
            .ok_or_else(|| "no active control session".to_string())?;
        match route {
            ActiveRoute::Direct(control_addr) => {
                let target = SocketAddr::new(control_addr.ip(), port);
                let stream = tokio::time::timeout(timeout, TcpStream::connect(target))
                    .await
                    .map_err(|_| format!("connect timeout to {target}"))?
                    .map_err(|e| format!("connect {target}: {e}"))?;
                let _ = stream.set_nodelay(true);
                let peer_addr = stream.peer_addr().unwrap_or(target);
                Ok((RelayStream::Plain(stream), peer_addr))
            }
            ActiveRoute::Relayed {
                relay_addr,
                target_device_id,
                relay_token,
            } => {
                let (stream, peer_addr) = relay_dial(
                    &relay_addr,
                    &target_device_id,
                    channel,
                    relay_token.as_deref(),
                    timeout,
                )
                .await
                .map_err(|e| format!("relay dial {} ({}): {e}", relay_addr, channel.as_str()))?;
                Ok((stream, peer_addr))
            }
        }
    }

    pub fn peer_ports(&self) -> PeerPorts {
        *self.peer_ports.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn peer_platform(&self) -> Option<String> {
        self.peer_platform
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Current control-channel round-trip time in milliseconds, or `-1` when unavailable.
    pub fn rtt_ms(&self) -> i32 {
        let v = self.rtt_ms.load(Ordering::Acquire);
        if v < 0 {
            -1
        } else {
            v.min(i32::MAX as i64) as i32
        }
    }

    pub fn control_epoch(&self) -> u64 {
        self.control_epoch.load(Ordering::Acquire)
    }

    pub fn subchannel_epoch(&self) -> u64 {
        self.subchannel_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn subchannel_reset_notify(&self) -> Arc<tokio::sync::Notify> {
        self.subchannel_reset_notify.clone()
    }

    /// Notify the transport worker that network interfaces or reachability changed:
    /// wakes reconnect backoff immediately, resets direct/LAN promotion probes,
    /// bumps `subchannel_epoch` so RD/Mirror probes recover on the new path without
    /// aborting healthy active file transfers, and sends an immediate keepalive ping.
    pub fn on_network_changed(&self) {
        self.subchannel_epoch.fetch_add(1, Ordering::AcqRel);
        self.subchannel_reset_notify.notify_waiters();
        self.network_changed.store(true, Ordering::Release);
        self.network_notify.notify_waiters();
        self.promote_notify.notify_waiters();
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn trust(&self) -> Arc<Mutex<MemoryTrustStore>> {
        self.trust.clone()
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn platform(&self) -> &str {
        &self.platform
    }

    pub(crate) fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    /// Ask the loop to stop. Idempotent; wakes any blocked dial/backoff wait immediately.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stop_notify.notify_waiters();
    }
}

/// Load or create the persisted mobile identity and return its `tdev_...` device ID.
pub fn load_or_create_device_id(data_dir: &Path) -> Result<String, ClientError> {
    let identity = load_or_create_identity(data_dir)?;
    Ok(identity.device_id().as_str().to_string())
}

/// One mobile client. `start` / `start_multi` / `start_multi_with_relay` consumes it
/// and spawns the worker thread.
pub struct AndroidClient {
    identity: Identity,
    data_dir: PathBuf,
    name: String,
    platform: String,
    host_id: Option<String>,
    trust: Arc<Mutex<MemoryTrustStore>>,
}

impl AndroidClient {
    /// Load the persisted identity (creating it on first run) and trust.
    pub fn load_or_create(
        data_dir: impl Into<PathBuf>,
        name: impl Into<String>,
    ) -> Result<Self, ClientError> {
        Self::load_or_create_with_platform(data_dir, name, "android")
    }

    /// Load the persisted identity and trust with an explicit platform tag (`"android"` | `"ios"`).
    pub fn load_or_create_with_platform(
        data_dir: impl Into<PathBuf>,
        name: impl Into<String>,
        platform: impl Into<String>,
    ) -> Result<Self, ClientError> {
        let data_dir = data_dir.into();
        let identity = load_or_create_identity(&data_dir)?;
        let trust = load_trust(&data_dir);
        let plat = platform.into();
        let platform = if plat.trim().is_empty() {
            "android".to_string()
        } else {
            plat.trim().to_string()
        };
        Ok(Self {
            identity,
            data_dir,
            name: name.into(),
            platform,
            host_id: None,
            trust: Arc::new(Mutex::new(trust)),
        })
    }

    /// Associate a persisted `SavedHost::id` so `last_addr` and `device_id` are
    /// updated on successful control connection.
    pub fn with_host_id(mut self, host_id: impl Into<String>) -> Self {
        let raw = host_id.into();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            self.host_id = Some(trimmed.to_string());
        }
        self
    }

    pub fn device_id(&self) -> DeviceId {
        self.identity.device_id().clone()
    }

    pub fn id_pk(&self) -> [u8; 32] {
        *self.identity.id_pk()
    }

    /// Spawn the connect/reconnect loop on a dedicated thread for a single endpoint.
    pub fn start(self, addr: SocketAddr, pin: Option<[u8; 8]>, once: bool) -> SessionHandle {
        self.start_multi(vec![addr], pin, once)
    }

    /// Spawn the connect/reconnect loop on a dedicated thread, trying `addrs` in
    /// priority order on each connect/reconnect attempt.
    pub fn start_multi(
        self,
        addrs: Vec<SocketAddr>,
        pin: Option<[u8; 8]>,
        once: bool,
    ) -> SessionHandle {
        self.start_multi_with_relay(addrs, None, pin, once)
            .expect("start android session")
    }

    /// Spawn the connect/reconnect loop, trying direct `addrs` first and failing over
    /// to `relay` (`TRLY1`) if direct endpoints fail or are empty.
    pub fn start_multi_with_relay(
        self,
        addrs: Vec<SocketAddr>,
        relay: Option<RelayTarget>,
        pin: Option<[u8; 8]>,
        once: bool,
    ) -> Result<SessionHandle, ClientError> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let rt_handle = rt.handle().clone();

        let (outbound_tx, outbound_rx) = mpsc::channel::<InnerFrame>(OUTBOUND_QUEUE_CAP);
        let state = Arc::new(Mutex::new(Inner::Idle));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_notify = Arc::new(tokio::sync::Notify::new());
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let clips = Arc::new(Mutex::new(Vec::new()));
        let received_files = Arc::new(Mutex::new(VecDeque::new()));
        let file_transfers = Arc::new(Mutex::new(VecDeque::new()));
        let pending_files = Arc::new(Mutex::new(HashMap::new()));
        let pending_out = Arc::new(Mutex::new(HashMap::new()));
        let file_rx_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_RX));
        let file_tx_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_TX));
        let handoffs = Arc::new(Mutex::new(VecDeque::new()));
        let latest_media_state = Arc::new(Mutex::new(None));
        let locate_events = Arc::new(Mutex::new(VecDeque::new()));
        let active_remote_sessions = Arc::new(Mutex::new(Vec::new()));
        let pull_mirror_requests = Arc::new(Mutex::new(Vec::new()));
        let remote_resps = Arc::new(Mutex::new(VecDeque::new()));
        let remote_resp_notify = Arc::new(tokio::sync::Notify::new());
        let remote_closes = Arc::new(Mutex::new(VecDeque::new()));
        let remote_close_notify = Arc::new(tokio::sync::Notify::new());
        let active_addr = Arc::new(Mutex::new(None));
        let active_route = Arc::new(Mutex::new(None));
        let peer_ports = Arc::new(Mutex::new(PeerPorts::default()));
        let peer_caps = Arc::new(Mutex::new(Vec::new()));
        let peer_platform = Arc::new(Mutex::new(None));
        let rtt_ms = Arc::new(AtomicI64::new(-1));
        let control_epoch = Arc::new(AtomicU64::new(0));
        let session_drop_notify = Arc::new(tokio::sync::Notify::new());
        let subchannel_epoch = Arc::new(AtomicU64::new(0));
        let subchannel_reset_notify = Arc::new(tokio::sync::Notify::new());
        let media_volume_pct = Arc::new(AtomicU8::new(DEFAULT_MEDIA_VOLUME_PCT));
        let network_changed = Arc::new(AtomicBool::new(false));
        let network_notify = Arc::new(tokio::sync::Notify::new());
        let promote_notify = Arc::new(tokio::sync::Notify::new());
        let identity = Arc::new(self.identity);
        let device_name = Arc::new(self.name);
        let platform = Arc::new(self.platform);

        let handle = SessionHandle {
            outbound_tx: outbound_tx.clone(),
            inbox: inbox.clone(),
            clips: clips.clone(),
            clip_seq: Arc::new(AtomicU64::new(0)),
            received_files: received_files.clone(),
            file_transfers: file_transfers.clone(),
            pending_files: pending_files.clone(),
            pending_out: pending_out.clone(),
            file_tx_sem: file_tx_sem.clone(),
            handoffs: handoffs.clone(),
            latest_media_state: latest_media_state.clone(),
            locate_events: locate_events.clone(),
            active_remote_sessions: active_remote_sessions.clone(),
            pull_mirror_requests: pull_mirror_requests.clone(),
            remote_resps: remote_resps.clone(),
            remote_resp_notify: remote_resp_notify.clone(),
            remote_closes: remote_closes.clone(),
            remote_close_notify: remote_close_notify.clone(),
            state: state.clone(),
            active_addr: active_addr.clone(),
            active_route: active_route.clone(),
            peer_ports: peer_ports.clone(),
            peer_caps: peer_caps.clone(),
            peer_platform: peer_platform.clone(),
            rtt_ms: rtt_ms.clone(),
            control_epoch: control_epoch.clone(),
            session_drop_notify: session_drop_notify.clone(),
            subchannel_epoch: subchannel_epoch.clone(),
            subchannel_reset_notify: subchannel_reset_notify.clone(),
            media_volume_pct: media_volume_pct.clone(),
            network_changed: network_changed.clone(),
            network_notify: network_notify.clone(),
            promote_notify: promote_notify.clone(),
            identity: identity.clone(),
            trust: self.trust.clone(),
            device_name: device_name.clone(),
            platform: platform.clone(),
            runtime: rt_handle,
            stop: stop.clone(),
            stop_notify: stop_notify.clone(),
        };

        let worker = Worker {
            identity,
            data_dir: self.data_dir,
            host_id: self.host_id,
            name: device_name,
            platform,
            trust: self.trust,
            addrs,
            relay,
            pin,
            once,
            state,
            active_addr,
            active_route,
            peer_ports,
            peer_caps,
            peer_platform,
            rtt_ms,
            control_epoch,
            session_drop_notify,
            subchannel_epoch,
            subchannel_reset_notify,
            media_volume_pct,
            network_changed,
            network_notify,
            stop,
            stop_notify,
            outbound_tx,
            inbox,
            clips,
            received_files,
            file_transfers,
            pull_mirror_requests,
            remote_resps,
            remote_resp_notify,
            remote_closes,
            remote_close_notify,
            bound_file_port: Arc::new(Mutex::new(None)),
            pending_files,
            pending_out,
            file_rx_sem,
            file_tx_sem,
            handoffs,
            latest_media_state,
            locate_events,
            active_remote_sessions,
            remote_hb_seq: Arc::new(AtomicU64::new(0)),
            learned_lan_addrs: Arc::new(Mutex::new(Vec::new())),
            preferred_direct_addr: Arc::new(Mutex::new(None)),
            promote_notify,
            promote_requested: Arc::new(AtomicBool::new(false)),
        };

        std::thread::Builder::new()
            .name("tetherly-android".into())
            .spawn(move || {
                rt.block_on(worker.run_loop(outbound_rx));
            })?;
        Ok(handle)
    }
}

fn session_config_with_caps(
    identity: Identity,
    name: &str,
    platform: &str,
    pin: Option<[u8; 8]>,
    trust: Arc<Mutex<MemoryTrustStore>>,
    bound_file_port: Option<u16>,
) -> SessionConfig {
    let mut caps: Vec<String> = PHONE_CAPS.iter().map(|s| (*s).to_string()).collect();
    if let Some(port) = bound_file_port {
        caps.push(format!("fileport={port}"));
    }
    SessionConfig {
        identity,
        name: name.to_string(),
        platform: platform.to_string(),
        trust,
        lockout: Arc::new(Mutex::new(LockoutTable::default())),
        tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
        pin,
        pin_created_ms: SystemClock.unix_ms(),
        clock: Arc::new(SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: false,
        screen_only: false,
        caps: Some(caps),
    }
}

/// Build the phone's session config. Shared by the reconnect worker and the
/// one-shot latency bench so both use the identical capability advertisement.
fn session_config(
    identity: Identity,
    name: &str,
    platform: &str,
    pin: Option<[u8; 8]>,
    trust: Arc<Mutex<MemoryTrustStore>>,
) -> SessionConfig {
    session_config_with_caps(identity, name, platform, pin, trust, None)
}

/// Measure the phone→desktop→phone round-trip over the real session, one sample
/// per ping the desktop answers with its pong.
pub async fn rtt_bench(
    addr: SocketAddr,
    data_dir: PathBuf,
    name: &str,
    pin: Option<[u8; 8]>,
    count: usize,
    gap: Duration,
) -> Result<Vec<u64>, String> {
    let identity = load_or_create_identity(&data_dir).map_err(|e| e.to_string())?;
    let trust = Arc::new(Mutex::new(load_trust(&data_dir)));
    let cfg = session_config(identity, name, "android", pin, trust.clone());
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| "tcp connect timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let _ = stream.set_nodelay(true);
    let peer_addr = stream.peer_addr().unwrap_or(addr);
    let mut sess = dial_session(stream, peer_addr, &cfg)
        .await
        .map_err(|e| e.to_string())?;
    if let Err(e) = save_trust(&data_dir, &trust.lock().unwrap_or_else(|e| e.into_inner())) {
        warn!(%e, "android trust persist failed");
    }
    let mut samples = Vec::with_capacity(count);
    for i in 0..count {
        let sent_ms = SystemClock.unix_ms();
        let t0 = std::time::Instant::now();
        sess.send_bounded(ping(sent_ms))
            .await
            .map_err(|e| e.to_string())?;
        // Wait for the pong that echoes sent_ms (ignore unrelated inbound).
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            match tokio::time::timeout_at(deadline, sess.recv_inner()).await {
                Ok(Ok(frame)) if frame.ty == TYPE_PONG => {
                    if decode_unix_ms(&frame.payload) == Some(sent_ms) {
                        samples.push(t0.elapsed().as_micros() as u64);
                        break;
                    }
                }
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return Err(e.to_string()),
                Err(_) => return Err(format!("pong timeout at sample {}", i + 1)),
            }
        }
        if i + 1 < count {
            tokio::time::sleep(gap).await;
        }
    }
    Ok(samples)
}

fn parse_port_cap(caps: &[String], prefix: &str) -> Option<u16> {
    caps.iter().find_map(|c| {
        c.strip_prefix(prefix)
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&p| p != 0)
    })
}

fn apply_caps_ports(ports: &mut PeerPorts, caps: &[String]) {
    if let Some(p) = parse_port_cap(caps, "screenport=") {
        ports.screen_port = p;
    }
    if let Some(p) = parse_port_cap(caps, "inputport=") {
        ports.input_port = p;
    }
    if let Some(p) = caps.iter().find_map(|c| {
        c.strip_prefix("fileport=")
            .and_then(|s| s.parse::<u16>().ok())
    }) {
        ports.file_port = p;
    }
}

struct Worker {
    identity: Arc<Identity>,
    data_dir: PathBuf,
    host_id: Option<String>,
    name: Arc<String>,
    platform: Arc<String>,
    trust: Arc<Mutex<MemoryTrustStore>>,
    addrs: Vec<SocketAddr>,
    relay: Option<RelayTarget>,
    pin: Option<[u8; 8]>,
    once: bool,
    state: Arc<Mutex<Inner>>,
    active_addr: Arc<Mutex<Option<SocketAddr>>>,
    active_route: Arc<Mutex<Option<ActiveRoute>>>,
    peer_ports: Arc<Mutex<PeerPorts>>,
    peer_caps: Arc<Mutex<Vec<String>>>,
    peer_platform: Arc<Mutex<Option<String>>>,
    rtt_ms: Arc<AtomicI64>,
    control_epoch: Arc<AtomicU64>,
    session_drop_notify: Arc<tokio::sync::Notify>,
    subchannel_epoch: Arc<AtomicU64>,
    subchannel_reset_notify: Arc<tokio::sync::Notify>,
    media_volume_pct: Arc<AtomicU8>,
    network_changed: Arc<AtomicBool>,
    network_notify: Arc<tokio::sync::Notify>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<tokio::sync::Notify>,
    outbound_tx: mpsc::Sender<InnerFrame>,
    inbox: Arc<Mutex<Vec<NotifyReply>>>,
    clips: Arc<Mutex<Vec<String>>>,
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    file_transfers: Arc<Mutex<VecDeque<FileTransferStatus>>>,
    pull_mirror_requests: Arc<Mutex<Vec<RemoteSessionRequestFrame>>>,
    remote_resps: Arc<Mutex<VecDeque<RemoteSessionRespFrame>>>,
    remote_resp_notify: Arc<tokio::sync::Notify>,
    remote_closes: Arc<Mutex<VecDeque<String>>>,
    remote_close_notify: Arc<tokio::sync::Notify>,
    bound_file_port: Arc<Mutex<Option<u16>>>,
    pending_files: Arc<Mutex<HashMap<String, PendingFileOffer>>>,
    pending_out: Arc<Mutex<HashMap<String, PendingOutboundFile>>>,
    file_rx_sem: Arc<Semaphore>,
    file_tx_sem: Arc<Semaphore>,
    handoffs: Arc<Mutex<VecDeque<HandoffEvent>>>,
    latest_media_state: Arc<Mutex<Option<(MediaStateFrame, u64)>>>,
    locate_events: Arc<Mutex<VecDeque<LocateEvent>>>,
    active_remote_sessions: Arc<Mutex<Vec<String>>>,
    remote_hb_seq: Arc<AtomicU64>,
    learned_lan_addrs: Arc<Mutex<Vec<SocketAddr>>>,
    preferred_direct_addr: Arc<Mutex<Option<SocketAddr>>>,
    promote_notify: Arc<tokio::sync::Notify>,
    promote_requested: Arc<AtomicBool>,
}

impl Worker {
    fn set(&self, inner: Inner) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = inner;
    }

    fn session_config(&self) -> SessionConfig {
        let file_port = *self
            .bound_file_port
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        session_config_with_caps(
            (*self.identity).clone(),
            &self.name,
            &self.platform,
            self.pin,
            self.trust.clone(),
            file_port,
        )
    }

    fn build_caps_update_frame(&self) -> Option<InnerFrame> {
        let mut caps: Vec<String> = PHONE_CAPS.iter().map(|s| (*s).to_string()).collect();
        if let Some(port) = *self
            .bound_file_port
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            caps.push(format!("fileport={port}"));
        }
        CapsUpdate {
            caps,
            node_name: Some((*self.name).clone()),
        }
        .to_frame()
        .ok()
    }

    fn persist_trust(&self) {
        let store = self.trust.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = save_trust(&self.data_dir, &store) {
            warn!(%e, "android trust persist failed");
        }
    }

    fn persist_host_connection(&self, peer: &DeviceId, route: &ActiveRoute) {
        let direct_addr = match route {
            ActiveRoute::Direct(sa) => Some(*sa),
            ActiveRoute::Relayed { .. } => None,
        };
        if let Err(e) = update_host_connection(
            &self.data_dir,
            self.host_id.as_deref(),
            Some(peer.as_str()),
            direct_addr,
        ) {
            warn!(%e, "android saved host last_addr persist failed");
        }
    }

    fn file_transfer_ctx(&self) -> FileTransferContext {
        FileTransferContext {
            received_files: self.received_files.clone(),
            file_transfers: self.file_transfers.clone(),
            outbound_tx: self.outbound_tx.clone(),
            stop: self.stop.clone(),
            stop_notify: self.stop_notify.clone(),
            rx_sem: self.file_rx_sem.clone(),
        }
    }

    fn bump_control_epoch(&self) {
        self.control_epoch.fetch_add(1, Ordering::AcqRel);
        self.session_drop_notify.notify_waiters();
        self.subchannel_epoch.fetch_add(1, Ordering::AcqRel);
        self.subchannel_reset_notify.notify_waiters();
    }

    fn merge_peer_caps(&self, caps: &[String]) {
        let mut guard = self.peer_caps.lock().unwrap_or_else(|e| e.into_inner());
        for cap in caps {
            if !guard.iter().any(|existing| existing == cap) {
                guard.push(cap.clone());
            }
        }
    }

    fn prune_expired_pending_files(&self) {
        let ttl = Duration::from_millis(FILE_TOKEN_TTL_MS);
        let now = Instant::now();
        let expired_in: Vec<(String, PendingFileOffer)> = {
            let mut guard = self.pending_files.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, v)| now.saturating_duration_since(v.created_at) >= ttl)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| guard.remove(&k).map(|v| (k, v)))
                .collect()
        };
        for (tid, offer) in expired_in {
            offer.cancel_notify.notify_waiters();
            finish_transfer_error_or_cancelled(
                &self.file_transfers,
                &tid,
                &offer.cancel_flag,
                "offer expired",
            );
        }

        let expired_out: Vec<(String, PendingOutboundFile)> = {
            let mut guard = self.pending_out.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, v)| now.saturating_duration_since(v.created_at) >= ttl)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| guard.remove(&k).map(|v| (k, v)))
                .collect()
        };
        for (tid, out) in expired_out {
            out.cancel_notify.notify_waiters();
            finish_transfer_error_or_cancelled(
                &self.file_transfers,
                &tid,
                &out.cancel_flag,
                "offer expired",
            );
            if let Ok(rej) = (FileDecision {
                transfer_id: tid,
                resume_from: None,
                reverse_pull: false,
            })
            .reject_frame()
            {
                let _ = self.outbound_tx.try_send(rej);
            }
        }
    }

    fn cleanup_on_session_drop(&self, outbound_rx: &mut mpsc::Receiver<InnerFrame>) {
        let pending_in: Vec<(String, PendingFileOffer)> = {
            let mut guard = self.pending_files.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().collect()
        };
        for (tid, offer) in pending_in {
            offer.cancel_notify.notify_waiters();
            finish_transfer_error_or_cancelled(
                &self.file_transfers,
                &tid,
                &offer.cancel_flag,
                "session disconnected",
            );
        }

        let pending_out: Vec<(String, PendingOutboundFile)> = {
            let mut guard = self.pending_out.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().collect()
        };
        for (tid, out) in pending_out {
            out.cancel_notify.notify_waiters();
            finish_transfer_error_or_cancelled(
                &self.file_transfers,
                &tid,
                &out.cancel_flag,
                "session disconnected",
            );
        }

        // Any active inbound/outbound transfer bound to this dropped session cannot
        // complete control-plane FileDone or receive further control signals.
        {
            let mut guard = self
                .file_transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for entry in guard.iter_mut() {
                if entry.state == "receiving" || entry.state == "sending" {
                    entry.cancel_notify.notify_waiters();
                    if entry.cancel_flag.load(Ordering::Acquire) {
                        entry.state = "cancelled".to_string();
                        entry.error = None;
                    } else {
                        entry.state = "failed".to_string();
                        entry.error = Some("session disconnected".to_string());
                    }
                }
            }
        }

        // Clear session-scoped desktop->mobile states so stale handoffs, media
        // snapshots, or locate alerts never leak across reconnects.
        self.handoffs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self
            .latest_media_state
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.locate_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.media_volume_pct
            .store(DEFAULT_MEDIA_VOLUME_PCT, Ordering::Release);
        *self.peer_platform.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.active_remote_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        // Drain stale session-scoped outbound frames so a reconnected Noise session
        // never transmits old FileAccept/FileOffer/RemoteSession/Clip/Handoff/Media frames.
        let mut drained = 0usize;
        while outbound_rx.try_recv().is_ok() {
            drained += 1;
        }
        if drained > 0 {
            tracing::debug!(
                drained,
                "drained stale outbound control frames on disconnect"
            );
        }
    }

    async fn drain_file_transfers_on_shutdown(&self) {
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            let _ = tokio::join!(
                self.file_rx_sem.acquire_many(MAX_CONCURRENT_FILE_RX as u32),
                self.file_tx_sem.acquire_many(MAX_CONCURRENT_FILE_TX as u32),
            );
        })
        .await;
    }

    async fn run_loop(&self, mut outbound_rx: mpsc::Receiver<InnerFrame>) {
        self.run_loop_inner(&mut outbound_rx).await;
        self.drain_file_transfers_on_shutdown().await;
    }

    async fn run_loop_inner(&self, outbound_rx: &mut mpsc::Receiver<InnerFrame>) {
        if self.addrs.is_empty() && self.relay.is_none() {
            self.set(Inner::Error("no target addresses".to_string()));
            return;
        }
        if let Ok(listener) = TcpListener::bind("0.0.0.0:0").await {
            if let Ok(local) = listener.local_addr() {
                *self
                    .bound_file_port
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(local.port());
            }
            spawn_file_listener(
                listener,
                self.pending_files.clone(),
                self.file_transfer_ctx(),
            );
        } else {
            warn!("android failed to bind local file receive port");
        }

        let mut backoff = RECONNECT_MIN;
        loop {
            let stop_dial = self.stop_notify.notified();
            tokio::pin!(stop_dial);
            stop_dial.as_mut().enable();
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            self.network_changed.store(false, Ordering::Release);
            self.set(Inner::Connecting);
            let dial_res = tokio::select! {
                _ = &mut stop_dial => return,
                res = self.dial_any() => res,
            };
            let mut immediate_retry = false;
            match dial_res {
                Ok((mut sess, route)) => {
                    let peer = sess.peer_id.clone();
                    let is_relayed = matches!(route, ActiveRoute::Relayed { .. });
                    info!(
                        peer = %peer,
                        route = %classify_route_kind(Some(&route)),
                        freshly_paired = sess.freshly_paired,
                        "android session up"
                    );
                    self.persist_trust();
                    self.persist_host_connection(&peer, &route);
                    self.rtt_ms.store(-1, Ordering::Release);
                    *self.active_addr.lock().unwrap_or_else(|e| e.into_inner()) = match &route {
                        ActiveRoute::Direct(sa) => Some(*sa),
                        ActiveRoute::Relayed { .. } => None,
                    };
                    *self.active_route.lock().unwrap_or_else(|e| e.into_inner()) = Some(route);
                    *self.peer_platform.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(sess.peer_hello.platform.clone());
                    {
                        let mut caps = self.peer_caps.lock().unwrap_or_else(|e| e.into_inner());
                        *caps = sess.peer_hello.caps.clone();
                    }
                    self.media_volume_pct
                        .store(DEFAULT_MEDIA_VOLUME_PCT, Ordering::Release);
                    {
                        let mut ports = self.peer_ports.lock().unwrap_or_else(|e| e.into_inner());
                        *ports = PeerPorts::default();
                        apply_caps_ports(&mut ports, &sess.peer_hello.caps);
                    }
                    self.promote_requested.store(false, Ordering::Release);
                    self.set(Inner::Connected(peer));
                    backoff = RECONNECT_MIN;
                    let outcome = self.serve(&mut sess, outbound_rx, is_relayed).await;
                    self.rtt_ms.store(-1, Ordering::Release);
                    *self.active_addr.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    *self.active_route.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    self.peer_caps
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clear();
                    self.cleanup_on_session_drop(outbound_rx);
                    self.bump_control_epoch();
                    match outcome {
                        Ok(()) => {
                            immediate_retry = self.promote_requested.swap(false, Ordering::AcqRel);
                            self.set(if immediate_retry {
                                Inner::Connecting
                            } else {
                                Inner::Idle
                            });
                        }
                        Err(e) => {
                            warn!(%e, "android session ended");
                            self.set(Inner::Error(e.to_string()));
                        }
                    }
                    if self.once || self.stop.load(Ordering::SeqCst) {
                        return;
                    }
                }
                Err(e) => {
                    warn!(%e, "android dial failed");
                    self.set(Inner::Error(e.to_string()));
                    if self.once || self.stop.load(Ordering::SeqCst) {
                        return;
                    }
                }
            }
            if immediate_retry {
                continue;
            }
            let stop_sleep = self.stop_notify.notified();
            tokio::pin!(stop_sleep);
            stop_sleep.as_mut().enable();
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            let net_sleep = self.network_notify.notified();
            tokio::pin!(net_sleep);
            net_sleep.as_mut().enable();
            if self.network_changed.swap(false, Ordering::AcqRel) {
                backoff = RECONNECT_MIN;
                continue;
            }
            tokio::select! {
                _ = &mut stop_sleep => return,
                _ = &mut net_sleep => {
                    self.network_changed.store(false, Ordering::Release);
                    backoff = RECONNECT_MIN;
                    continue;
                }
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    }

    async fn dial_one(
        &self,
        addr: SocketAddr,
        timeout: Duration,
    ) -> Result<ActiveSession, NetError> {
        let stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
            .await
            .map_err(|_| {
                NetError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "tcp connect timed out",
                ))
            })??;
        let _ = stream.set_nodelay(true);
        let peer_addr = stream.peer_addr().unwrap_or(addr);
        dial_session(stream, peer_addr, &self.session_config()).await
    }

    fn direct_candidates(&self) -> Vec<SocketAddr> {
        let mut candidates = Vec::new();
        if let Some(pref) = self
            .preferred_direct_addr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            candidates.push(pref);
        }
        for &sa in &self.addrs {
            if !candidates.contains(&sa) {
                candidates.push(sa);
            }
        }
        let learned = self
            .learned_lan_addrs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for &sa in learned.iter() {
            if !candidates.contains(&sa) {
                candidates.push(sa);
            }
        }
        candidates
    }

    fn probe_candidates(&self) -> Vec<SocketAddr> {
        let mut candidates = Vec::new();
        for &sa in &self.addrs {
            if !candidates.contains(&sa) {
                candidates.push(sa);
            }
        }
        let learned = self
            .learned_lan_addrs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for &sa in learned.iter() {
            if !candidates.contains(&sa) {
                candidates.push(sa);
            }
        }
        candidates
    }

    async fn dial_any(&self) -> Result<(ActiveSession, ActiveRoute), NetError> {
        let direct_addrs = self.direct_candidates();
        let per_addr_timeout = if direct_addrs.len() > 1 || self.relay.is_some() {
            MULTI_CONNECT_TIMEOUT
        } else {
            CONNECT_TIMEOUT
        };
        let mut last_err: Option<NetError> = None;
        for addr in direct_addrs {
            if self.stop.load(Ordering::SeqCst) {
                return Err(NetError::Io(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "stopped",
                )));
            }
            match self.dial_one(addr, per_addr_timeout).await {
                Ok(sess) => return Ok((sess, ActiveRoute::Direct(addr))),
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        if let Some(ref relay) = self.relay {
            if self.stop.load(Ordering::SeqCst) {
                return Err(NetError::Io(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "stopped",
                )));
            }
            let target_dev = relay
                .target_device_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match target_dev {
                Some(dev_id) => {
                    match relay_dial(
                        &relay.relay_addr,
                        dev_id,
                        RelayChannel::Control,
                        relay.relay_token.as_deref(),
                        CONNECT_TIMEOUT,
                    )
                    .await
                    {
                        Ok((stream, peer_addr)) => {
                            match dial_session(stream, peer_addr, &self.session_config()).await {
                                Ok(sess) => {
                                    let route = ActiveRoute::Relayed {
                                        relay_addr: relay.relay_addr.clone(),
                                        target_device_id: sess.peer_id.as_str().to_string(),
                                        relay_token: relay.relay_token.clone(),
                                    };
                                    return Ok((sess, route));
                                }
                                Err(e) => last_err = Some(e),
                            }
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
                None => {
                    last_err = Some(NetError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "relay requires host device_id",
                    )));
                }
            }
        }
        Err(last_err.unwrap_or(NetError::Timeout))
    }

    fn push_inbox_reply(inbox: &Mutex<Vec<NotifyReply>>, reply: NotifyReply) {
        let mut guard = inbox.lock().unwrap_or_else(|e| e.into_inner());
        // Idempotent: last write wins for one uid+app.
        guard.retain(|r| !(r.uid == reply.uid && r.app_id == reply.app_id));
        if guard.len() >= INBOX_MAX_LEN {
            let overflow = guard.len() + 1 - INBOX_MAX_LEN;
            guard.drain(0..overflow);
        }
        guard.push(reply);
    }

    fn push_clip(&self, text: String) {
        if text.is_empty() {
            return;
        }
        let mut guard = self.clips.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= INBOX_MAX_LEN {
            let overflow = guard.len() + 1 - INBOX_MAX_LEN;
            guard.drain(0..overflow);
        }
        guard.push(text);
    }

    fn push_pull_mirror(&self, req: RemoteSessionRequestFrame) {
        let mut guard = self
            .pull_mirror_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|r| r.session_id != req.session_id);
        if guard.len() >= REMOTE_SIGNAL_CAP {
            let overflow = guard.len() + 1 - REMOTE_SIGNAL_CAP;
            guard.drain(0..overflow);
        }
        guard.push(req);
    }

    fn push_remote_resp(&self, resp: RemoteSessionRespFrame) {
        {
            let mut guard = self.remote_resps.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|r| r.session_id != resp.session_id);
            if guard.len() >= REMOTE_SIGNAL_CAP {
                guard.pop_front();
            }
            guard.push_back(resp);
        }
        self.remote_resp_notify.notify_waiters();
    }

    fn push_remote_close(&self, session_id: String) {
        {
            let mut guard = self.remote_closes.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.iter().any(|s| s == &session_id) {
                if guard.len() >= REMOTE_SIGNAL_CAP {
                    guard.pop_front();
                }
                guard.push_back(session_id);
            }
        }
        self.remote_close_notify.notify_waiters();
    }

    fn push_handoff(&self, ho: ResourceHandoffFrame) {
        let Ok(sanitized) = ResourceHandoffValidator::validate(&ho.url, None) else {
            return;
        };
        if !matches!(sanitized.scheme.as_str(), "http" | "https") {
            return;
        }
        let clean_title = sanitize_handoff_title(&ho.title);
        let id = ho.id.trim().to_string();
        let received_ms = if ho.timestamp_ms > 0 {
            ho.timestamp_ms
        } else {
            SystemClock.unix_ms()
        };
        let event = HandoffEvent {
            id,
            url: sanitized.url,
            title: clean_title,
            auto_open: ho.auto_open_requested,
            received_ms,
        };
        let mut guard = self.handoffs.lock().unwrap_or_else(|e| e.into_inner());
        while guard.len() >= HANDOFF_QUEUE_MAX {
            guard.pop_front();
        }
        guard.push_back(event);
    }

    fn push_media_state(&self, st: MediaStateFrame) {
        self.media_volume_pct
            .store(st.volume_percent.min(100), Ordering::Release);
        let updated_ms = if st.timestamp_ms > 0 {
            st.timestamp_ms
        } else {
            SystemClock.unix_ms()
        };
        *self
            .latest_media_state
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((st, updated_ms));
    }

    fn push_locate_event(&self, ev: LocateEvent) {
        let mut guard = self.locate_events.lock().unwrap_or_else(|e| e.into_inner());
        while guard.len() >= LOCATE_EVENT_QUEUE_MAX {
            guard.pop_front();
        }
        guard.push_back(ev);
    }

    fn update_learned_lan_addrs(&self, caps: &[String]) {
        let Some(lan_ips_str) = caps.iter().find_map(|c| c.strip_prefix("lanips=")) else {
            return;
        };
        let default_port = parse_port_cap(caps, "controlport=")
            .or_else(|| self.addrs.first().map(|sa| sa.port()))
            .unwrap_or(CONTROL_PORT);
        let mut out = Vec::new();
        for raw in lan_ips_str.split(',').take(MAX_LAN_PROMOTE_IPS) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(ip) = trimmed.parse::<IpAddr>() {
                if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() {
                    let sa = SocketAddr::new(ip, default_port);
                    if !out.contains(&sa) {
                        out.push(sa);
                    }
                }
            }
        }
        *self
            .learned_lan_addrs
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = out;
    }

    fn register_pending_file(&self, transfer_id: String, offer: PendingFileOffer) {
        self.prune_expired_pending_files();
        let evicted: Option<(String, PendingFileOffer)> = {
            let mut guard = self.pending_files.lock().unwrap_or_else(|e| e.into_inner());
            let mut evicted = None;
            if guard.len() >= PENDING_FILE_MAX {
                if let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.created_at)
                    .map(|(k, _)| k.clone())
                {
                    if let Some(old_offer) = guard.remove(&oldest_key) {
                        evicted = Some((oldest_key, old_offer));
                    }
                }
            }
            guard.insert(transfer_id, offer);
            evicted
        };
        if let Some((evicted_tid, old_offer)) = evicted {
            old_offer.cancel_notify.notify_waiters();
            finish_transfer_error_or_cancelled(
                &self.file_transfers,
                &evicted_tid,
                &old_offer.cancel_flag,
                "offer evicted",
            );
        }
    }

    async fn handle_file_offer(
        &self,
        sess: &mut ActiveSession,
        offer: FileOffer,
        caps_sent: &mut bool,
        is_relayed: bool,
    ) -> Result<(), NetError> {
        let tid = offer.transfer_id.trim().to_string();
        if offer.files.len() != 1 {
            send_file_reject(sess, &tid).await?;
            return Ok(());
        }
        let first = &offer.files[0];
        if first.bundle.is_some() {
            warn!(
                transfer = %tid,
                bundle = ?first.bundle,
                "rejecting unsupported bundled offer on mobile"
            );
            send_file_reject(sess, &tid).await?;
            return Ok(());
        }
        let total_size = first.size;

        let bound_port = *self
            .bound_file_port
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let peer_file_port = self
            .peer_ports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .file_port;
        // Prefer TFLR reverse-pull whenever peer_file_port > 0 (avoids carrier/NAT
        // inbound TCP blocks), falling back to our bound listener only when
        // !is_relayed && peer_file_port == 0.
        let use_reverse_pull = is_relayed || peer_file_port > 0 || bound_port.is_none();
        let pull_route = if use_reverse_pull {
            self.active_route
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            None
        };

        if tid.is_empty()
            || tid.len() > 128
            || total_size > FILE_MAX
            || (use_reverse_pull && pull_route.is_none())
        {
            send_file_reject(sess, &tid).await?;
            return Ok(());
        }

        let inbox_dir = self.data_dir.join("inbox");
        if let Err(e) = std::fs::create_dir_all(&inbox_dir) {
            warn!(%e, "failed to create inbox directory");
            send_file_reject(sess, &tid).await?;
            return Ok(());
        }

        let safe_name = sanitize_inbound_filename(&first.name);
        let token = file_token(sess.handshake_hash(), tid.as_bytes());
        let (cancel_flag, cancel_notify) =
            register_file_transfer(&self.file_transfers, &tid, &safe_name, total_size);
        let offer_ctx = PendingFileOffer {
            file_name: safe_name,
            size: total_size,
            expected_sha256: first.sha256.to_ascii_lowercase(),
            token,
            inbox_dir,
            sha256_trailer: first.sha256_trailer,
            created_at: Instant::now(),
            cancel_flag,
            cancel_notify,
        };

        if !*caps_sent {
            if let Some(caps_frame) = self.build_caps_update_frame() {
                sess.send_bounded(caps_frame).await?;
                *caps_sent = true;
            }
        }

        if let Some(route) = pull_route {
            if let Ok(accept) = FileDecision::accept_reverse_pull(tid.clone(), None).accept_frame()
            {
                sess.send_bounded(accept).await?;
                let ctx = self.file_transfer_ctx();
                tokio::spawn(async move {
                    if let Err(e) =
                        pull_file_over_route(route, peer_file_port, tid, offer_ctx, ctx).await
                    {
                        warn!(%e, "reverse-pull mobile file receive failed");
                    }
                });
            }
            return Ok(());
        }

        self.register_pending_file(tid.clone(), offer_ctx);

        if let Ok(accept) = (FileDecision {
            transfer_id: tid,
            resume_from: None,
            reverse_pull: false,
        })
        .accept_frame()
        {
            sess.send_bounded(accept).await?;
        }
        Ok(())
    }

    async fn handle_inbound(
        &self,
        sess: &mut ActiveSession,
        frame: InnerFrame,
        caps_sent: &mut bool,
        is_relayed: bool,
    ) -> Result<(), NetError> {
        match frame.ty {
            TYPE_PING => {
                let ts = decode_unix_ms(&frame.payload).unwrap_or(0);
                sess.send_bounded(pong(ts)).await?;
            }
            TYPE_PONG => {
                if let Some(sent_ms) = decode_unix_ms(&frame.payload) {
                    if let Some(rtt) = compute_rtt_ms(sent_ms, SystemClock.unix_ms()) {
                        self.rtt_ms.store(rtt, Ordering::Release);
                    }
                }
            }
            TYPE_NOTIFY_REPLY => match NotifyReply::from_payload(&frame.payload) {
                Ok(reply) => Self::push_inbox_reply(&self.inbox, reply),
                Err(e) => warn!(%e, "malformed notify.reply dropped"),
            },
            TYPE_CLIP_SET => match ClipSet::from_payload(&frame.payload) {
                Ok(clip) => {
                    if let Some(text) = clip.text {
                        self.push_clip(text);
                    }
                }
                Err(e) => warn!(%e, "malformed clip.set dropped"),
            },
            TYPE_CAPS_UPDATE => match CapsUpdate::from_payload(&frame.payload) {
                Ok(update) => {
                    {
                        let mut ports = self.peer_ports.lock().unwrap_or_else(|e| e.into_inner());
                        apply_caps_ports(&mut ports, &update.caps);
                    }
                    self.merge_peer_caps(&update.caps);
                    self.update_learned_lan_addrs(&update.caps);
                    if !*caps_sent {
                        if let Some(caps_frame) = self.build_caps_update_frame() {
                            sess.send_bounded(caps_frame).await?;
                            *caps_sent = true;
                        }
                    }
                }
                Err(e) => warn!(%e, "malformed caps.update dropped"),
            },
            TYPE_RESOURCE_HANDOFF => match ResourceHandoffFrame::from_payload(&frame.payload) {
                Ok(ho) => {
                    self.push_handoff(ho);
                }
                Err(e) => warn!(%e, "malformed resource.handoff dropped"),
            },
            TYPE_MEDIA_STATE => match MediaStateFrame::from_payload(&frame.payload) {
                Ok(st) => {
                    self.push_media_state(st);
                }
                Err(e) => warn!(%e, "malformed media.state dropped"),
            },
            TYPE_LOCATE_REQUEST => match LocateRequestFrame::from_payload(&frame.payload) {
                Ok(req) => {
                    if !req.request_id.trim().is_empty() {
                        let received_ms = if req.timestamp_ms > 0 {
                            req.timestamp_ms
                        } else {
                            SystemClock.unix_ms()
                        };
                        self.push_locate_event(LocateEvent::Start {
                            request_id: req.request_id,
                            duration_secs: u16::try_from(req.duration_secs).unwrap_or(u16::MAX),
                            override_silent: req.override_silent,
                            message: req.message.unwrap_or_default(),
                            received_ms,
                        });
                    }
                }
                Err(e) => warn!(%e, "malformed locate.request dropped"),
            },
            TYPE_LOCATE_STOP => match LocateStopFrame::from_payload(&frame.payload) {
                Ok(stop) => {
                    let received_ms = if stop.timestamp_ms > 0 {
                        stop.timestamp_ms
                    } else {
                        SystemClock.unix_ms()
                    };
                    self.push_locate_event(LocateEvent::Stop {
                        request_id: stop.request_id.unwrap_or_default(),
                        received_ms,
                    });
                }
                Err(e) => warn!(%e, "malformed locate.stop dropped"),
            },
            TYPE_FILE_OFFER => match FileOffer::from_payload(&frame.payload) {
                Ok(offer) => {
                    self.handle_file_offer(sess, offer, caps_sent, is_relayed)
                        .await?
                }
                Err(e) => warn!(%e, "malformed file.offer dropped"),
            },
            TYPE_FILE_ACCEPT => match FileDecision::from_payload(&frame.payload) {
                Ok(dec) => {
                    self.handle_outbound_file_accept(sess, dec).await?;
                }
                Err(e) => warn!(%e, "malformed file.accept dropped"),
            },
            TYPE_FILE_REJECT => match FileDecision::from_payload(&frame.payload) {
                Ok(dec) => {
                    self.handle_outbound_file_reject(&dec.transfer_id);
                }
                Err(e) => warn!(%e, "malformed file.reject dropped"),
            },
            TYPE_FILE_DONE => match FileDone::from_payload(&frame.payload) {
                Ok(done) => {
                    self.handle_outbound_file_done(&done.transfer_id);
                }
                Err(e) => warn!(%e, "malformed file.done dropped"),
            },
            TYPE_REMOTE_SESSION_REQUEST => {
                match RemoteSessionRequestFrame::from_payload(&frame.payload) {
                    Ok(mut req) => {
                        req.sanitize();
                        if !req.session_id.is_empty()
                            && req.effective_direction() == RemoteSessionDirection::PullMirror
                        {
                            self.push_pull_mirror(req);
                        }
                    }
                    Err(e) => warn!(%e, "malformed remote_session.request dropped"),
                }
            }
            TYPE_REMOTE_SESSION_RESP => {
                match RemoteSessionRespFrame::from_payload(&frame.payload) {
                    Ok(mut resp) => {
                        resp.sanitize();
                        if !resp.session_id.is_empty() {
                            self.push_remote_resp(resp);
                        }
                    }
                    Err(e) => warn!(%e, "malformed remote_session.resp dropped"),
                }
            }
            TYPE_REMOTE_SESSION_CLOSE => {
                match RemoteSessionCloseFrame::from_payload(&frame.payload) {
                    Ok(mut close) => {
                        close.sanitize();
                        if !close.session_id.is_empty() {
                            self.push_remote_close(close.session_id);
                        }
                    }
                    Err(e) => warn!(%e, "malformed remote_session.close dropped"),
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn spawn_lan_promotion_probe(
        &self,
        probe_in_flight: &Arc<AtomicBool>,
        probe_seq: &Arc<AtomicU64>,
        probe_abort: &mut Option<tokio::task::AbortHandle>,
    ) {
        let candidates = self.probe_candidates();
        if candidates.is_empty() {
            return;
        }
        if probe_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let my_seq = probe_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let in_flight = probe_in_flight.clone();
        let seq_ref = probe_seq.clone();
        let preferred_direct = self.preferred_direct_addr.clone();
        let promote_requested = self.promote_requested.clone();
        let promote_notify = self.promote_notify.clone();
        let control_epoch = self.control_epoch.clone();
        let session_drop_notify = self.session_drop_notify.clone();
        let subchannel_epoch = self.subchannel_epoch.clone();
        let subchannel_reset_notify = self.subchannel_reset_notify.clone();
        let stop = self.stop.clone();

        let jh = tokio::spawn(async move {
            let mut set = tokio::task::JoinSet::new();
            for sa in candidates {
                set.spawn(async move {
                    match tokio::time::timeout(LAN_PROMOTE_CONNECT_TIMEOUT, TcpStream::connect(sa))
                        .await
                    {
                        Ok(Ok(_stream)) => Some(sa),
                        _ => None,
                    }
                });
            }
            while let Some(res) = set.join_next().await {
                if stop.load(Ordering::Acquire) || seq_ref.load(Ordering::Acquire) != my_seq {
                    break;
                }
                if let Ok(Some(sa)) = res {
                    info!(%sa, "lan/overlay probe succeeded; promoting relayed session to direct");
                    *preferred_direct.lock().unwrap_or_else(|e| e.into_inner()) = Some(sa);
                    promote_requested.store(true, Ordering::Release);
                    control_epoch.fetch_add(1, Ordering::AcqRel);
                    session_drop_notify.notify_waiters();
                    subchannel_epoch.fetch_add(1, Ordering::AcqRel);
                    subchannel_reset_notify.notify_waiters();
                    promote_notify.notify_one();
                    set.abort_all();
                    break;
                }
            }
            if seq_ref.load(Ordering::Acquire) == my_seq {
                in_flight.store(false, Ordering::Release);
            }
        });
        *probe_abort = Some(jh.abort_handle());
    }

    async fn serve(
        &self,
        sess: &mut ActiveSession,
        outbound_rx: &mut mpsc::Receiver<InnerFrame>,
        is_relayed: bool,
    ) -> Result<(), NetError> {
        let clock = SystemClock;
        let mut liveness = Liveness::new(clock.monotonic_ms());
        let mut heartbeat = tokio::time::interval(liveness.heartbeat());
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat.tick().await;
        let mut lan_probe = tokio::time::interval(LAN_PROMOTE_INTERVAL);
        lan_probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        lan_probe.tick().await;
        let mut remote_hb = tokio::time::interval(INPUT_TUNNEL_HEARTBEAT_INTERVAL);
        remote_hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        remote_hb.tick().await;
        let probe_in_flight = Arc::new(AtomicBool::new(false));
        let probe_seq = Arc::new(AtomicU64::new(0));
        let mut probe_abort: Option<tokio::task::AbortHandle> = None;
        let mut caps_sent = false;
        let mut sent = 0u64;

        loop {
            let stop_notified = self.stop_notify.notified();
            tokio::pin!(stop_notified);
            stop_notified.as_mut().enable();
            if self.stop.load(Ordering::SeqCst) {
                if let Some(h) = probe_abort.take() {
                    h.abort();
                }
                return Ok(());
            }

            let promote_notified = self.promote_notify.notified();
            tokio::pin!(promote_notified);
            promote_notified.as_mut().enable();
            if is_relayed && self.promote_requested.load(Ordering::Acquire) {
                if let Some(h) = probe_abort.take() {
                    h.abort();
                }
                return Ok(());
            }

            let net_notified = self.network_notify.notified();
            tokio::pin!(net_notified);
            net_notified.as_mut().enable();
            if self.network_changed.swap(false, Ordering::AcqRel) {
                if let Some(h) = probe_abort.take() {
                    h.abort();
                }
                probe_seq.fetch_add(1, Ordering::AcqRel);
                probe_in_flight.store(false, Ordering::Release);
                heartbeat.reset();
                sess.send_bounded(ping(clock.unix_ms())).await?;
                if is_relayed {
                    lan_probe.reset();
                    self.spawn_lan_promotion_probe(&probe_in_flight, &probe_seq, &mut probe_abort);
                }
                continue;
            }

            tokio::select! {
                biased;
                _ = &mut stop_notified => {
                    if let Some(h) = probe_abort.take() {
                        h.abort();
                    }
                    return Ok(());
                }
                _ = &mut promote_notified, if is_relayed => {
                    if self.promote_requested.load(Ordering::Acquire) {
                        if let Some(h) = probe_abort.take() {
                            h.abort();
                        }
                        return Ok(());
                    }
                }
                _ = &mut net_notified => {
                    self.network_changed.store(false, Ordering::Release);
                    if let Some(h) = probe_abort.take() {
                        h.abort();
                    }
                    probe_seq.fetch_add(1, Ordering::AcqRel);
                    probe_in_flight.store(false, Ordering::Release);
                    heartbeat.reset();
                    sess.send_bounded(ping(clock.unix_ms())).await?;
                    if is_relayed {
                        lan_probe.reset();
                        self.spawn_lan_promotion_probe(&probe_in_flight, &probe_seq, &mut probe_abort);
                    }
                }
                outbound = outbound_rx.recv() => {
                    match outbound {
                        Some(frame) => {
                            sess.send_bounded(frame).await?;
                            sent += 1;
                            if self.once && sent > 0 {
                                if let Some(h) = probe_abort.take() {
                                    h.abort();
                                }
                                return Ok(());
                            }
                        }
                        None => {
                            if let Some(h) = probe_abort.take() {
                                h.abort();
                            }
                            return Ok(());
                        }
                    }
                }
                inbound = sess.recv_inner() => {
                    let frame = inbound?;
                    liveness.on_inbound(clock.monotonic_ms());
                    self.handle_inbound(sess, frame, &mut caps_sent, is_relayed)
                        .await?;
                }
                _ = lan_probe.tick(), if is_relayed => {
                    self.spawn_lan_promotion_probe(&probe_in_flight, &probe_seq, &mut probe_abort);
                }
                _ = heartbeat.tick() => {
                    self.prune_expired_pending_files();
                    let now_mono = clock.monotonic_ms();
                    if liveness.is_expired(now_mono) {
                        if let Some(h) = probe_abort.take() {
                            h.abort();
                        }
                        return Err(NetError::Timeout);
                    }
                    sess.send_bounded(ping(clock.unix_ms())).await?;
                }
                _ = remote_hb.tick() => {
                    let sids: Vec<String> = self
                        .active_remote_sessions
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    for sid in sids {
                        let seq = self.remote_hb_seq.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Ok(frame) = (InputTunnelHeartbeatFrame {
                            session_id: sid,
                            seq,
                            timestamp_ms: clock.unix_ms(),
                        })
                        .to_frame()
                        {
                            sess.send_bounded(frame).await?;
                        }
                    }
                }
            }
        }
    }

    async fn handle_outbound_file_accept(
        &self,
        sess: &mut ActiveSession,
        dec: FileDecision,
    ) -> Result<(), NetError> {
        let tid = dec.transfer_id.trim().to_string();
        let Some(out) = self
            .pending_out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&tid)
        else {
            return Ok(());
        };
        if out.cancel_flag.load(Ordering::Acquire) {
            mark_file_transfer_cancelled(&self.file_transfers, &tid);
            return Ok(());
        }
        let start = dec.resume_from.unwrap_or(0);
        if start > out.size || (start < out.size && start % CHUNK as u64 != 0) {
            finish_transfer_error_or_cancelled(
                &self.file_transfers,
                &tid,
                &out.cancel_flag,
                "invalid resume offset",
            );
            send_file_reject(sess, &tid).await?;
            return Ok(());
        }
        if start == out.size && out.size > 0 {
            let mut guard = self
                .file_transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard
                .iter_mut()
                .find(|t| t.transfer_id == tid && t.direction == "outbound")
            {
                if entry.state != "cancelled" {
                    entry.bytes_transferred = out.size;
                    entry.state = "completed".to_string();
                    entry.error = None;
                }
            }
            return Ok(());
        }

        let Some(route) = self
            .active_route
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            finish_transfer_error_or_cancelled(
                &self.file_transfers,
                &tid,
                &out.cancel_flag,
                "session disconnected",
            );
            return Ok(());
        };
        let peer_file_port = self
            .peer_ports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .file_port;
        let token = file_token(sess.handshake_hash(), tid.as_bytes());
        if start > 0 {
            update_outbound_transfer_progress(&self.file_transfers, &tid, start);
        }

        let file_transfers = self.file_transfers.clone();
        let file_tx_sem = self.file_tx_sem.clone();
        let stop = self.stop.clone();
        let stop_notify = self.stop_notify.clone();
        let control_epoch_ref = self.control_epoch.clone();
        let drop_notify = self.session_drop_notify.clone();
        let expected_epoch = self.control_epoch.load(Ordering::Acquire);

        tokio::spawn(async move {
            let permit = tokio::select! {
                biased;
                _ = wait_cancel(&out.cancel_flag, &out.cancel_notify) => {
                    finish_transfer_error_or_cancelled(&file_transfers, &tid, &out.cancel_flag, "transfer cancelled");
                    return;
                }
                _ = wait_stop(&stop, &stop_notify) => {
                    finish_transfer_error_or_cancelled(&file_transfers, &tid, &out.cancel_flag, "detached");
                    return;
                }
                _ = wait_session_drop(&control_epoch_ref, expected_epoch, &drop_notify) => {
                    finish_transfer_error_or_cancelled(&file_transfers, &tid, &out.cancel_flag, "session disconnected");
                    return;
                }
                p = file_tx_sem.acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => {
                        finish_transfer_error_or_cancelled(&file_transfers, &tid, &out.cancel_flag, "tx semaphore closed");
                        return;
                    }
                }
            };
            let send_res = upload_outbound_file(
                route,
                peer_file_port,
                tid.clone(),
                out.clone(),
                token,
                start,
                file_transfers.clone(),
                stop.clone(),
                stop_notify.clone(),
                control_epoch_ref.clone(),
                drop_notify.clone(),
                expected_epoch,
            )
            .await;
            drop(permit);
            let mut data_stream = match send_res {
                Ok(stream) => stream,
                Err(e) => {
                    warn!(transfer = %tid, %e, "outbound mobile file send failed");
                    finish_transfer_error_or_cancelled(
                        &file_transfers,
                        &tid,
                        &out.cancel_flag,
                        &e.to_string(),
                    );
                    return;
                }
            };
            // Keep `data_stream` alive until control-plane `FileDone` / cancel / stop:
            // `adbd` reverse converts early write-side shutdown or socket close into `A_CLSE`,
            // which can race ahead of flushed payload chunks and surface as `early eof`.
            wait_outbound_file_done(
                &file_transfers,
                &tid,
                &out.cancel_flag,
                &out.cancel_notify,
                &stop,
                &stop_notify,
                &control_epoch_ref,
                expected_epoch,
                &drop_notify,
                OUTBOUND_FILE_DONE_TIMEOUT,
            )
            .await;
            let _ = tokio::time::timeout(Duration::from_secs(2), data_stream.shutdown()).await;
            drop(data_stream);
        });
        Ok(())
    }

    fn handle_outbound_file_reject(&self, transfer_id: &str) {
        let tid = transfer_id.trim();
        if tid.is_empty() {
            return;
        }
        let removed = self
            .pending_out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(tid);
        if let Some(out) = removed {
            out.cancel_notify.notify_waiters();
        }
        let mut guard = self
            .file_transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard
            .iter_mut()
            .find(|t| t.transfer_id == tid && t.direction == "outbound")
        {
            if entry.state == "sending" {
                entry.cancel_notify.notify_waiters();
                if entry.cancel_flag.load(Ordering::Acquire) {
                    entry.state = "cancelled".to_string();
                    entry.error = None;
                } else {
                    entry.state = "failed".to_string();
                    entry.error = Some("rejected by peer".to_string());
                }
            }
        }
    }

    fn handle_outbound_file_done(&self, transfer_id: &str) {
        let tid = transfer_id.trim();
        if tid.is_empty() {
            return;
        }
        self.pending_out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(tid);
        let mut guard = self
            .file_transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard
            .iter_mut()
            .find(|t| t.transfer_id == tid && t.direction == "outbound")
        {
            if entry.state == "sending" {
                entry.bytes_transferred = entry.total_bytes;
                entry.state = "completed".to_string();
                entry.error = None;
                entry.cancel_notify.notify_waiters();
            }
        }
    }
}

async fn send_file_reject(sess: &mut ActiveSession, tid: &str) -> Result<(), NetError> {
    if !tid.is_empty() {
        if let Ok(rej) = (FileDecision {
            transfer_id: tid.to_string(),
            resume_from: None,
            reverse_pull: false,
        })
        .reject_frame()
        {
            sess.send_bounded(rej).await?;
        }
    }
    Ok(())
}

fn step_media_volume(vol: &AtomicU8, delta: i16) -> u8 {
    let mut cur = vol.load(Ordering::Acquire);
    loop {
        let clamped = cur.min(100) as i16;
        let next = (clamped + delta).clamp(0, 100) as u8;
        match vol.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return next,
            Err(actual) => cur = actual,
        }
    }
}

fn sanitize_handoff_title(raw: &str) -> String {
    let cleaned: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if cleaned.len() <= HANDOFF_TITLE_MAX {
        return cleaned;
    }
    let mut end = HANDOFF_TITLE_MAX;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].to_string()
}

fn allocate_outbound_transfer_id(device_id: &str, file_name: &str) -> String {
    let seq = NEXT_OUTBOUND_TRANSFER_SEQ.fetch_add(1, Ordering::Relaxed);
    let now_us = SystemClock.unix_us();
    let mut hasher = IncrementalSha256::new();
    hasher.update(device_id.as_bytes());
    hasher.update(&seq.to_le_bytes());
    hasher.update(&now_us.to_le_bytes());
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(file_name.as_bytes());
    let digest = hasher.finalize_bytes();
    format!("tr_{}", hex_lower(&digest[..8]))
}

fn insert_file_transfer_status(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
    direction: &str,
    file_name: &str,
    total_bytes: u64,
    initial_state: &str,
) -> (Arc<AtomicBool>, Arc<tokio::sync::Notify>) {
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_notify = Arc::new(tokio::sync::Notify::new());
    let mut guard = file_transfers.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|t| t.transfer_id != transfer_id);
    while guard.len() >= MAX_TRACKED_FILE_TRANSFERS {
        if let Some(pos) = guard
            .iter()
            .position(|t| t.state != "receiving" && t.state != "sending")
        {
            guard.remove(pos);
        } else {
            guard.pop_front();
        }
    }
    guard.push_back(FileTransferStatus {
        transfer_id: transfer_id.to_string(),
        direction: direction.to_string(),
        file_name: file_name.to_string(),
        bytes_received: 0,
        bytes_transferred: 0,
        total_bytes,
        state: initial_state.to_string(),
        error: None,
        cancel_flag: cancel_flag.clone(),
        cancel_notify: cancel_notify.clone(),
    });
    (cancel_flag, cancel_notify)
}

fn register_file_transfer(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
    file_name: &str,
    total_bytes: u64,
) -> (Arc<AtomicBool>, Arc<tokio::sync::Notify>) {
    insert_file_transfer_status(
        file_transfers,
        transfer_id,
        "inbound",
        file_name,
        total_bytes,
        "receiving",
    )
}

fn register_outbound_file_transfer(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
    file_name: &str,
    total_bytes: u64,
) -> (Arc<AtomicBool>, Arc<tokio::sync::Notify>) {
    insert_file_transfer_status(
        file_transfers,
        transfer_id,
        "outbound",
        file_name,
        total_bytes,
        "sending",
    )
}

fn update_file_transfer_progress(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
    bytes_received: u64,
) {
    let mut guard = file_transfers.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard
        .iter_mut()
        .find(|t| t.transfer_id == transfer_id && t.state == "receiving")
    {
        let clamped = bytes_received.min(entry.total_bytes);
        entry.bytes_received = clamped;
        entry.bytes_transferred = clamped;
    }
}

fn update_outbound_transfer_progress(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
    bytes_transferred: u64,
) {
    let mut guard = file_transfers.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard
        .iter_mut()
        .find(|t| t.transfer_id == transfer_id && t.state == "sending")
    {
        entry.bytes_transferred = bytes_transferred.min(entry.total_bytes);
    }
}

fn mark_file_transfer_cancelled(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
) {
    let mut guard = file_transfers.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.iter_mut().find(|t| t.transfer_id == transfer_id) {
        entry.cancel_flag.store(true, Ordering::Release);
        entry.cancel_notify.notify_waiters();
        entry.state = "cancelled".to_string();
        entry.error = None;
    }
}

fn finish_transfer_error_or_cancelled(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
    cancel_flag: &AtomicBool,
    err_msg: &str,
) {
    let mut guard = file_transfers.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.iter_mut().find(|t| t.transfer_id == transfer_id) {
        if entry.state == "completed" || entry.state == "failed" || entry.state == "cancelled" {
            return;
        }
        if cancel_flag.load(Ordering::Acquire) {
            entry.state = "cancelled".to_string();
            entry.error = None;
        } else {
            entry.state = "failed".to_string();
            entry.error = Some(err_msg.to_string());
        }
        entry.cancel_notify.notify_waiters();
    }
}

async fn wait_cancel(cancel_flag: &AtomicBool, cancel_notify: &tokio::sync::Notify) {
    loop {
        let fut = cancel_notify.notified();
        tokio::pin!(fut);
        fut.as_mut().enable();
        if cancel_flag.load(Ordering::Acquire) {
            return;
        }
        fut.await;
    }
}

async fn wait_stop(stop: &AtomicBool, stop_notify: &tokio::sync::Notify) {
    loop {
        let fut = stop_notify.notified();
        tokio::pin!(fut);
        fut.as_mut().enable();
        if stop.load(Ordering::Acquire) {
            return;
        }
        fut.await;
    }
}

async fn wait_session_drop(
    control_epoch: &AtomicU64,
    expected_epoch: u64,
    drop_notify: &tokio::sync::Notify,
) {
    loop {
        let fut = drop_notify.notified();
        tokio::pin!(fut);
        fut.as_mut().enable();
        if control_epoch.load(Ordering::Acquire) != expected_epoch {
            return;
        }
        fut.await;
    }
}

fn is_transfer_terminal(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
) -> bool {
    let guard = file_transfers.lock().unwrap_or_else(|e| e.into_inner());
    match guard.iter().find(|t| t.transfer_id == transfer_id) {
        Some(entry) => {
            entry.state == "completed" || entry.state == "failed" || entry.state == "cancelled"
        }
        None => true,
    }
}

#[allow(clippy::too_many_arguments)]
async fn wait_outbound_file_done(
    file_transfers: &Mutex<VecDeque<FileTransferStatus>>,
    transfer_id: &str,
    cancel_flag: &AtomicBool,
    cancel_notify: &tokio::sync::Notify,
    stop: &AtomicBool,
    stop_notify: &tokio::sync::Notify,
    control_epoch: &AtomicU64,
    expected_epoch: u64,
    drop_notify: &tokio::sync::Notify,
    done_timeout: Duration,
) {
    let deadline = tokio::time::sleep(done_timeout);
    tokio::pin!(deadline);
    loop {
        let state_fut = cancel_notify.notified();
        tokio::pin!(state_fut);
        state_fut.as_mut().enable();
        if is_transfer_terminal(file_transfers, transfer_id) {
            return;
        }
        tokio::select! {
            biased;
            _ = &mut state_fut => {
                if is_transfer_terminal(file_transfers, transfer_id) {
                    return;
                }
            }
            _ = wait_cancel(cancel_flag, cancel_notify) => {
                finish_transfer_error_or_cancelled(file_transfers, transfer_id, cancel_flag, "transfer cancelled");
                return;
            }
            _ = wait_stop(stop, stop_notify) => {
                finish_transfer_error_or_cancelled(file_transfers, transfer_id, cancel_flag, "detached");
                return;
            }
            _ = wait_session_drop(control_epoch, expected_epoch, drop_notify) => {
                finish_transfer_error_or_cancelled(file_transfers, transfer_id, cancel_flag, "session disconnected");
                return;
            }
            _ = &mut deadline => {
                finish_transfer_error_or_cancelled(
                    file_transfers,
                    transfer_id,
                    cancel_flag,
                    "peer file completion timeout",
                );
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn upload_outbound_file(
    route: ActiveRoute,
    peer_file_port: u16,
    transfer_id: String,
    offer: PendingOutboundFile,
    token: [u8; 32],
    start: u64,
    file_transfers: Arc<Mutex<VecDeque<FileTransferStatus>>>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<tokio::sync::Notify>,
    control_epoch: Arc<AtomicU64>,
    drop_notify: Arc<tokio::sync::Notify>,
    expected_epoch: u64,
) -> Result<RelayStream, NetError> {
    if offer.cancel_flag.load(Ordering::Acquire) {
        return Err(NetError::File("transfer cancelled".into()));
    }
    if stop.load(Ordering::Acquire) {
        return Err(NetError::File("detached".into()));
    }
    if control_epoch.load(Ordering::Acquire) != expected_epoch {
        return Err(NetError::File("session disconnected".into()));
    }

    let mut stream = tokio::select! {
        biased;
        _ = wait_cancel(&offer.cancel_flag, &offer.cancel_notify) => return Err(NetError::File("transfer cancelled".into())),
        _ = wait_stop(&stop, &stop_notify) => return Err(NetError::File("detached".into())),
        _ = wait_session_drop(&control_epoch, expected_epoch, &drop_notify) => {
            return Err(NetError::File("session disconnected".into()));
        }
        res = async {
            match route {
                ActiveRoute::Relayed {
                    relay_addr,
                    target_device_id,
                    relay_token,
                } => {
                    let (stream, _) = relay_dial(
                        &relay_addr,
                        &target_device_id,
                        RelayChannel::File,
                        relay_token.as_deref(),
                        CONNECT_TIMEOUT,
                    )
                    .await?;
                    Ok::<_, NetError>(stream)
                }
                ActiveRoute::Direct(control_addr) => {
                    if peer_file_port == 0 {
                        return Err(NetError::File("peer file port unavailable".into()));
                    }
                    let target = SocketAddr::new(control_addr.ip(), peer_file_port);
                    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target))
                        .await
                        .map_err(|_| NetError::Timeout)??;
                    let _ = tcp.set_nodelay(true);
                    Ok(RelayStream::Plain(tcp))
                }
            }
        } => res?,
    };

    let mut file = tokio::fs::File::open(&offer.path).await?;
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await?;
    }
    let mut reader = tokio::io::BufReader::with_capacity(256 * 1024, file);

    let tid_cb = transfer_id.clone();
    let transfers_cb = file_transfers.clone();
    let cf_cb = offer.cancel_flag.clone();
    let stop_cb = stop.clone();
    let total = offer.size;

    let send_fut = async {
        send_stream_from_with_progress(
            &mut reader,
            &mut stream,
            &token,
            &transfer_id,
            total,
            start,
            move |chan_offset, chunk_len| {
                if cf_cb.load(Ordering::Acquire) {
                    return Err(NetError::File("transfer cancelled".into()));
                }
                if stop_cb.load(Ordering::Acquire) {
                    return Err(NetError::File("detached".into()));
                }
                let sent = chan_offset.saturating_add(chunk_len as u64).min(total);
                update_outbound_transfer_progress(&transfers_cb, &tid_cb, sent);
                Ok(())
            },
        )
        .await?;
        if offer.sha256_trailer {
            send_digest_trailer(&mut stream, &token, &transfer_id, &offer.digest_bytes).await?;
        }
        stream.flush().await?;
        Ok::<(), NetError>(())
    };

    let send_res = tokio::select! {
        biased;
        _ = wait_cancel(&offer.cancel_flag, &offer.cancel_notify) => Err(NetError::File("transfer cancelled".into())),
        _ = wait_stop(&stop, &stop_notify) => Err(NetError::File("detached".into())),
        _ = wait_session_drop(&control_epoch, expected_epoch, &drop_notify) => Err(NetError::File("session disconnected".into())),
        res = send_fut => res,
    };
    send_res.map(|()| stream)
}

fn spawn_file_listener(
    listener: TcpListener,
    pending_files: Arc<Mutex<HashMap<String, PendingFileOffer>>>,
    ctx: FileTransferContext,
) {
    let permits = ctx.rx_sem.clone();
    tokio::spawn(async move {
        loop {
            let stop_fut = ctx.stop_notify.notified();
            tokio::pin!(stop_fut);
            stop_fut.as_mut().enable();
            if ctx.stop.load(Ordering::Acquire) {
                break;
            }
            tokio::select! {
                _ = &mut stop_fut => break,
                accepted = listener.accept() => {
                    let Ok((stream, _addr)) = accepted else {
                        continue;
                    };
                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let pending = pending_files.clone();
                    let rx_ctx = ctx.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        if let Err(e) = handle_inbound_file_stream(stream, pending, rx_ctx).await {
                            warn!(%e, "inbound mobile file receive failed");
                        }
                    });
                }
            }
        }
    });
}

async fn pull_file_over_route(
    route: ActiveRoute,
    peer_file_port: u16,
    transfer_id: String,
    offer: PendingFileOffer,
    ctx: FileTransferContext,
) -> Result<(), NetError> {
    let cancel_flag = offer.cancel_flag.clone();
    let res = pull_file_over_route_inner(
        route,
        peer_file_port,
        transfer_id.clone(),
        offer,
        ctx.clone(),
    )
    .await;
    if let Err(ref e) = res {
        finish_transfer_error_or_cancelled(
            &ctx.file_transfers,
            &transfer_id,
            &cancel_flag,
            &e.to_string(),
        );
    }
    res
}

async fn pull_file_over_route_inner(
    route: ActiveRoute,
    peer_file_port: u16,
    transfer_id: String,
    offer: PendingFileOffer,
    ctx: FileTransferContext,
) -> Result<(), NetError> {
    let cancel_notify = offer.cancel_notify.clone();
    let stop_notify = ctx.stop_notify.clone();
    let cancel_fut = cancel_notify.notified();
    tokio::pin!(cancel_fut);
    cancel_fut.as_mut().enable();
    let stop_fut = stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();

    if offer.cancel_flag.load(Ordering::Acquire) {
        return Err(NetError::File("transfer cancelled".into()));
    }
    if ctx.stop.load(Ordering::Acquire) {
        return Err(NetError::File("detached".into()));
    }

    let _permit = tokio::select! {
        biased;
        _ = &mut cancel_fut => return Err(NetError::File("transfer cancelled".into())),
        _ = &mut stop_fut => return Err(NetError::File("detached".into())),
        p = ctx.rx_sem.clone().acquire_owned() => {
            p.map_err(|_| NetError::File("file rx semaphore closed".into()))?
        }
    };

    let mut stream = tokio::select! {
        biased;
        _ = &mut cancel_fut => return Err(NetError::File("transfer cancelled".into())),
        _ = &mut stop_fut => return Err(NetError::File("detached".into())),
        res = async {
            match route {
                ActiveRoute::Relayed {
                    relay_addr,
                    target_device_id,
                    relay_token,
                } => {
                    let (stream, _) = relay_dial(
                        &relay_addr,
                        &target_device_id,
                        RelayChannel::File,
                        relay_token.as_deref(),
                        CONNECT_TIMEOUT,
                    )
                    .await?;
                    Ok::<_, NetError>(stream)
                }
                ActiveRoute::Direct(control_addr) => {
                    let target = SocketAddr::new(control_addr.ip(), peer_file_port);
                    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target))
                        .await
                        .map_err(|_| NetError::Timeout)??;
                    let _ = stream.set_nodelay(true);
                    Ok(RelayStream::Plain(stream))
                }
            }
        } => res?,
    };

    let tid_bytes = transfer_id.as_bytes();
    let tid_len = u16::try_from(tid_bytes.len()).map_err(|_| NetError::Handshake)?;
    let mut req = Vec::with_capacity(4 + 32 + 2 + tid_bytes.len() + 8);
    req.extend_from_slice(&FILE_REVERSE_PULL_MAGIC);
    req.extend_from_slice(&offer.token);
    req.extend_from_slice(&tid_len.to_be_bytes());
    req.extend_from_slice(tid_bytes);
    req.extend_from_slice(&0u64.to_be_bytes());
    tokio::select! {
        biased;
        _ = &mut cancel_fut => return Err(NetError::File("transfer cancelled".into())),
        _ = &mut stop_fut => return Err(NetError::File("detached".into())),
        res = async {
            stream.write_all(&req).await?;
            stream.flush().await?;
            Ok::<_, NetError>(())
        } => res?,
    };

    receive_file_from_stream(stream, transfer_id, offer, ctx).await
}

async fn read_first_chunk_authenticated<S: AsyncRead + Unpin>(
    stream: &mut S,
    transfer_id: &str,
    total: u64,
    token: &[u8; 32],
) -> Result<Vec<u8>, NetError> {
    let mut len_buf = [0u8; 4];
    tokio::time::timeout(FILE_CHUNK_TIMEOUT, stream.read_exact(&mut len_buf))
        .await
        .map_err(|_| NetError::Timeout)??;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > CHUNK + 64 {
        return Err(NetError::TooLarge);
    }
    let mut ct = vec![0u8; len];
    tokio::time::timeout(FILE_CHUNK_TIMEOUT, stream.read_exact(&mut ct))
        .await
        .map_err(|_| NetError::Timeout)??;
    let cipher = FileCipher::new(token);
    let mut aad = Vec::with_capacity(transfer_id.len() + 8);
    aad.extend_from_slice(transfer_id.as_bytes());
    aad.extend_from_slice(&0u64.to_le_bytes());
    let mut pt = Vec::with_capacity(len.min(CHUNK));
    cipher.open_into(&counter_nonce(1), &aad, &ct, &mut pt)?;
    if pt.is_empty()
        || (pt.len() as u64) > total
        || ((pt.len() as u64) < total && pt.len() != CHUNK)
    {
        return Err(NetError::Handshake);
    }
    Ok(pt)
}

async fn handle_inbound_file_stream(
    mut stream: TcpStream,
    pending_files: Arc<Mutex<HashMap<String, PendingFileOffer>>>,
    ctx: FileTransferContext,
) -> Result<(), NetError> {
    let _ = stream.set_nodelay(true);
    let stop_notify = ctx.stop_notify.clone();
    let stop_fut = stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();
    if ctx.stop.load(Ordering::Acquire) {
        return Err(NetError::File("detached".into()));
    }

    let (transfer_id, total, start) = tokio::select! {
        biased;
        _ = &mut stop_fut => return Err(NetError::File("detached".into())),
        hdr = read_header_with_timeout(&mut stream, FILE_HEADER_TIMEOUT) => hdr?,
    };

    // Peek offer WITHOUT removing it so an unauthenticated probe cannot delete
    // a legitimate PendingFileOffer before chunk-1 AEAD authentication passes.
    let peeked = {
        let guard = pending_files.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&transfer_id).cloned()
    }
    .ok_or_else(|| NetError::File("unknown transfer".into()))?;

    let ttl = Duration::from_millis(FILE_TOKEN_TTL_MS);
    if Instant::now().saturating_duration_since(peeked.created_at) >= ttl {
        pending_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&transfer_id);
        finish_transfer_error_or_cancelled(
            &ctx.file_transfers,
            &transfer_id,
            &peeked.cancel_flag,
            "offer expired",
        );
        return Err(NetError::File("offer expired".into()));
    }
    if peeked.cancel_flag.load(Ordering::Acquire) {
        pending_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&transfer_id);
        mark_file_transfer_cancelled(&ctx.file_transfers, &transfer_id);
        return Err(NetError::File("transfer cancelled".into()));
    }

    if start != 0 || total != peeked.size || total > FILE_MAX {
        return Err(NetError::Handshake);
    }

    let (first_chunk, pre_trailer) = if total > 0 {
        let pt = tokio::select! {
            biased;
            _ = &mut stop_fut => return Err(NetError::File("detached".into())),
            res = read_first_chunk_authenticated(&mut stream, &transfer_id, total, &peeked.token) => res?,
        };
        (Some(pt), None)
    } else if peeked.sha256_trailer {
        let tr = tokio::select! {
            biased;
            _ = &mut stop_fut => return Err(NetError::File("detached".into())),
            res = recv_digest_trailer(&mut stream, &peeked.token, &transfer_id) => res?,
        };
        (None, Some(tr))
    } else {
        (None, None)
    };

    let offer = {
        let mut guard = pending_files.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&transfer_id)
    }
    .ok_or_else(|| NetError::File("unknown transfer".into()))?;

    receive_file_after_header_with_prefix(
        stream,
        transfer_id,
        total,
        start,
        offer,
        ctx,
        first_chunk,
        pre_trailer,
    )
    .await
}

async fn receive_file_from_stream<S>(
    mut stream: S,
    transfer_id: String,
    offer: PendingFileOffer,
    ctx: FileTransferContext,
) -> Result<(), NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (rx_tid, total, start) =
        match read_header_with_timeout(&mut stream, FILE_HEADER_TIMEOUT).await {
            Ok(hdr) => hdr,
            Err(e) => {
                finish_transfer_error_or_cancelled(
                    &ctx.file_transfers,
                    &transfer_id,
                    &offer.cancel_flag,
                    &e.to_string(),
                );
                return Err(e);
            }
        };
    if rx_tid != transfer_id {
        finish_transfer_error_or_cancelled(
            &ctx.file_transfers,
            &transfer_id,
            &offer.cancel_flag,
            "transfer id mismatch",
        );
        return Err(NetError::Handshake);
    }
    receive_file_after_header_with_prefix(stream, transfer_id, total, start, offer, ctx, None, None)
        .await
}

#[allow(clippy::too_many_arguments)]
async fn receive_file_after_header_with_prefix<S>(
    mut stream: S,
    transfer_id: String,
    total: u64,
    start: u64,
    offer: PendingFileOffer,
    ctx: FileTransferContext,
    first_chunk: Option<Vec<u8>>,
    pre_trailer: Option<[u8; 32]>,
) -> Result<(), NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    static PART_SEQ: AtomicU64 = AtomicU64::new(1);

    if offer.cancel_flag.load(Ordering::Acquire) {
        mark_file_transfer_cancelled(&ctx.file_transfers, &transfer_id);
        return Err(NetError::File("transfer cancelled".into()));
    }
    if ctx.stop.load(Ordering::Acquire) {
        finish_transfer_error_or_cancelled(
            &ctx.file_transfers,
            &transfer_id,
            &offer.cancel_flag,
            "detached",
        );
        return Err(NetError::File("detached".into()));
    }

    if start != 0 || total != offer.size || total > FILE_MAX {
        finish_transfer_error_or_cancelled(
            &ctx.file_transfers,
            &transfer_id,
            &offer.cancel_flag,
            "file header mismatch",
        );
        return Err(NetError::Handshake);
    }
    if let Err(e) = std::fs::create_dir_all(&offer.inbox_dir) {
        finish_transfer_error_or_cancelled(
            &ctx.file_transfers,
            &transfer_id,
            &offer.cancel_flag,
            &e.to_string(),
        );
        return Err(NetError::Io(e));
    }

    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let safe_tid: String = transfer_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let part_path = offer.inbox_dir.join(format!(".{safe_tid}.{seq}.part"));
    struct PartFileCleanup(Option<PathBuf>);
    impl PartFileCleanup {
        fn disarm(&mut self) {
            self.0 = None;
        }
    }
    impl Drop for PartFileCleanup {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let mut part_cleanup = PartFileCleanup(Some(part_path.clone()));
    let mut part_file = match tokio::fs::File::create(&part_path).await {
        Ok(f) => f,
        Err(e) => {
            finish_transfer_error_or_cancelled(
                &ctx.file_transfers,
                &transfer_id,
                &offer.cancel_flag,
                &e.to_string(),
            );
            return Err(NetError::Io(e));
        }
    };

    let cancel_fut = offer.cancel_notify.notified();
    tokio::pin!(cancel_fut);
    cancel_fut.as_mut().enable();
    let stop_fut = ctx.stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();
    let recv_res = if offer.cancel_flag.load(Ordering::Acquire) {
        Err(NetError::File("transfer cancelled".into()))
    } else if ctx.stop.load(Ordering::Acquire) {
        Err(NetError::File("detached".into()))
    } else {
        let tid_cb = transfer_id.clone();
        let file_transfers_cb = ctx.file_transfers.clone();
        let cancel_flag_cb = offer.cancel_flag.clone();
        let stop_flag_cb = ctx.stop.clone();
        let recv_fut = async {
            let mut hasher = IncrementalSha256::new();
            let mut offset = start;
            if let Some(chunk1) = first_chunk {
                hasher.update(&chunk1);
                part_file.write_all(&chunk1).await?;
                offset = chunk1.len() as u64;
                update_file_transfer_progress(&file_transfers_cb, &tid_cb, offset.min(total));
            }
            let computed_digest = if offset < total {
                recv_chunks_to_sink(
                    &mut stream,
                    &mut part_file,
                    &offer.token,
                    &transfer_id,
                    total,
                    offset,
                    FILE_MAX,
                    hasher,
                    move |chan_offset, chunk_len| {
                        if cancel_flag_cb.load(Ordering::Acquire) {
                            return Err(NetError::File("transfer cancelled".into()));
                        }
                        if stop_flag_cb.load(Ordering::Acquire) {
                            return Err(NetError::File("detached".into()));
                        }
                        let bytes = chan_offset.saturating_add(chunk_len as u64).min(total);
                        update_file_transfer_progress(&file_transfers_cb, &tid_cb, bytes);
                        Ok(())
                    },
                )
                .await?
            } else {
                hasher.finalize_bytes()
            };
            let expected_trailer = if let Some(tr) = pre_trailer {
                Some(tr)
            } else if offer.sha256_trailer {
                Some(recv_digest_trailer(&mut stream, &offer.token, &transfer_id).await?)
            } else {
                None
            };
            part_file.flush().await?;
            let _ = part_file.sync_data().await;
            Ok::<_, NetError>((computed_digest, expected_trailer))
        };
        tokio::select! {
            biased;
            _ = &mut cancel_fut => Err(NetError::File("transfer cancelled".into())),
            _ = &mut stop_fut => Err(NetError::File("detached".into())),
            res = recv_fut => res,
        }
    };

    drop(part_file);

    let (digest, expected_trailer) = match recv_res {
        Ok(res) => res,
        Err(e) => {
            let _ = std::fs::remove_file(&part_path);
            finish_transfer_error_or_cancelled(
                &ctx.file_transfers,
                &transfer_id,
                &offer.cancel_flag,
                &e.to_string(),
            );
            return Err(e);
        }
    };

    let computed_hex = hex_lower(&digest);
    if let Some(expected_bytes) = expected_trailer {
        if digest != expected_bytes {
            let _ = std::fs::remove_file(&part_path);
            finish_transfer_error_or_cancelled(
                &ctx.file_transfers,
                &transfer_id,
                &offer.cancel_flag,
                "sha256 mismatch",
            );
            return Err(NetError::File("sha256 mismatch".into()));
        }
    } else if computed_hex != offer.expected_sha256 {
        let _ = std::fs::remove_file(&part_path);
        finish_transfer_error_or_cancelled(
            &ctx.file_transfers,
            &transfer_id,
            &offer.cancel_flag,
            "sha256 mismatch",
        );
        return Err(NetError::File("sha256 mismatch".into()));
    }

    if offer.cancel_flag.load(Ordering::Acquire) {
        let _ = std::fs::remove_file(&part_path);
        mark_file_transfer_cancelled(&ctx.file_transfers, &transfer_id);
        return Err(NetError::File("transfer cancelled".into()));
    }

    let final_path = match reserve_unique_inbox_path(&offer.inbox_dir, &offer.file_name) {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&part_path);
            finish_transfer_error_or_cancelled(
                &ctx.file_transfers,
                &transfer_id,
                &offer.cancel_flag,
                &e.to_string(),
            );
            return Err(NetError::Io(e));
        }
    };
    if let Err(e) = std::fs::rename(&part_path, &final_path) {
        let _ = std::fs::remove_file(&part_path);
        let _ = std::fs::remove_file(&final_path);
        finish_transfer_error_or_cancelled(
            &ctx.file_transfers,
            &transfer_id,
            &offer.cancel_flag,
            &e.to_string(),
        );
        return Err(NetError::Io(e));
    }
    part_cleanup.disarm();

    let cancelled_during_commit = {
        let mut guard = ctx.file_transfers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.iter_mut().find(|t| t.transfer_id == transfer_id) {
            if offer.cancel_flag.load(Ordering::Acquire) || entry.state == "cancelled" {
                entry.state = "cancelled".to_string();
                entry.error = None;
                true
            } else {
                entry.bytes_received = total;
                entry.bytes_transferred = total;
                entry.state = "completed".to_string();
                entry.error = None;
                false
            }
        } else {
            offer.cancel_flag.load(Ordering::Acquire)
        }
    };
    if cancelled_during_commit {
        let _ = std::fs::remove_file(&final_path);
        return Err(NetError::File("transfer cancelled".into()));
    }

    let final_name = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&offer.file_name)
        .to_string();
    let is_apk = final_name.to_ascii_lowercase().ends_with(".apk");
    let rec = ReceivedFile {
        id: transfer_id.clone(),
        name: final_name,
        path: final_path.to_string_lossy().into_owned(),
        size: total,
        is_apk,
    };
    {
        let mut queue = ctx.received_files.lock().unwrap_or_else(|e| e.into_inner());
        if queue.len() >= INBOX_MAX_LEN {
            queue.pop_front();
        }
        queue.push_back(rec);
    }

    if let Ok(done_frame) = (FileDone {
        transfer_id: transfer_id.clone(),
        sha256: computed_hex,
    })
    .to_frame()
    {
        if ctx.outbound_tx.try_send(done_frame).is_err() {
            warn!(transfer = %transfer_id, "outbound queue full dropping file.done");
        }
    }
    Ok(())
}

fn sanitize_inbound_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .filter(|&c| c != '\0' && !c.is_control())
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').trim();
    let full = cleaned.trim();
    if trimmed.is_empty() || full == "." || full == ".." {
        "file.bin".to_string()
    } else {
        full.to_string()
    }
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

fn reserve_unique_inbox_path(inbox_dir: &Path, safe_name: &str) -> std::io::Result<PathBuf> {
    let first = inbox_dir.join(safe_name);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&first)
    {
        Ok(_) => return Ok(first),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }

    let (stem, ext) = split_stem_ext(safe_name);
    for idx in 1u32..=10_000 {
        let candidate_name = if ext.is_empty() {
            format!("{stem} ({idx})")
        } else {
            format!("{stem} ({idx}).{ext}")
        };
        let candidate = inbox_dir.join(candidate_name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "inbox filename collision exhausted",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_caps_advertise_bidirectional_mobile_capabilities() {
        for expected in [
            "notify",
            "clip",
            "file",
            "screen",
            "screencodecs=h264",
            "screendisplays=1",
            "input",
            "inputunits=10000",
            "inputunicode=1",
            "inputtouch=1",
            "mobileactions=1",
            "reverse_mirror=1",
            "handoff",
            "media",
            "locate",
        ] {
            assert!(PHONE_CAPS.contains(&expected), "missing cap {expected}");
        }
    }

    #[test]
    fn state_codes_are_stable() {
        assert_eq!(Inner::Idle.code(), STATE_IDLE);
        assert_eq!(Inner::Connecting.code(), STATE_CONNECTING);
        assert_eq!(
            Inner::Connected(DeviceId::from_id_pk(&[0u8; 32])).code(),
            STATE_CONNECTED
        );
        assert_eq!(Inner::Error("x".into()).code(), STATE_ERROR);
    }

    #[test]
    fn stop_interrupts_reconnect_backoff_promptly() {
        let dir =
            std::env::temp_dir().join(format!("tetherly-android-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let client = AndroidClient::load_or_create(&dir, "TestPhone").unwrap();
        // Bind & close an ephemeral port so connect fails immediately with ConnectionRefused
        // and enters the exponential backoff wait.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        let handle = client.start(addr, None, false);
        std::thread::sleep(Duration::from_millis(80));
        let t0 = std::time::Instant::now();
        handle.stop();
        // Wait briefly to confirm stop wakes the backoff sleeper without spinning for 5s.
        std::thread::sleep(Duration::from_millis(20));
        assert!(t0.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inbox_reply_queue_is_bounded_at_max_len() {
        let inbox = Mutex::new(Vec::new());
        for i in 0..(INBOX_MAX_LEN + 10) {
            Worker::push_inbox_reply(
                &inbox,
                NotifyReply {
                    uid: format!("uid-{i}"),
                    app_id: "app.test".into(),
                    text: format!("msg-{i}"),
                },
            );
        }
        let guard = inbox.lock().unwrap();
        assert_eq!(guard.len(), INBOX_MAX_LEN);
        assert_eq!(guard.first().unwrap().uid, "uid-10");
        assert_eq!(
            guard.last().unwrap().uid,
            format!("uid-{}", INBOX_MAX_LEN + 9)
        );
    }

    #[tokio::test]
    async fn streamed_receive_verifies_sha256_trailer_and_cleans_up_on_mismatch() {
        use tetherly_core::frame::TYPE_FILE_DONE;
        use tetherly_core::SHA256_TRAILER_PLACEHOLDER;
        use tetherly_net::filechan::{send_chunks_from, send_digest_trailer};

        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-trailer-unit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let inbox_dir = dir.join("inbox");
        let payload = b"streamed trailer payload bytes".to_vec();
        let mut h = IncrementalSha256::new();
        h.update(&payload);
        let real_digest = h.finalize_bytes();
        let wrong_digest = [0xAAu8; 32];
        let token = [0x42u8; 32];

        // 1) Mismatched trailer must reject, mark failed with error, and leave inbox_dir empty.
        let received_files = Arc::new(Mutex::new(VecDeque::new()));
        let file_transfers = Arc::new(Mutex::new(VecDeque::new()));
        let (outbound_tx, mut outbound_rx) = mpsc::channel(8);
        let ctx = FileTransferContext {
            received_files: received_files.clone(),
            file_transfers: file_transfers.clone(),
            outbound_tx: outbound_tx.clone(),
            stop: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(tokio::sync::Notify::new()),
            rx_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_RX)),
        };
        let (mut writer, reader) = tokio::io::duplex(64 * 1024);
        let payload_bad = payload.clone();
        let sender_bad = tokio::spawn(async move {
            send_chunks_from(
                &mut writer,
                &token,
                "tr_bad_trailer",
                payload_bad.len() as u64,
                0,
                &payload_bad,
            )
            .await
            .unwrap();
            send_digest_trailer(&mut writer, &token, "tr_bad_trailer", &wrong_digest)
                .await
                .unwrap();
        });
        let (bad_cancel_flag, bad_cancel_notify) = register_file_transfer(
            &file_transfers,
            "tr_bad_trailer",
            "bad.bin",
            payload.len() as u64,
        );
        let offer_bad = PendingFileOffer {
            file_name: "bad.bin".into(),
            size: payload.len() as u64,
            expected_sha256: SHA256_TRAILER_PLACEHOLDER.to_string(),
            token,
            inbox_dir: inbox_dir.clone(),
            sha256_trailer: true,
            created_at: Instant::now(),
            cancel_flag: bad_cancel_flag,
            cancel_notify: bad_cancel_notify,
        };
        let err = receive_file_from_stream(reader, "tr_bad_trailer".into(), offer_bad, ctx.clone())
            .await
            .unwrap_err();
        sender_bad.await.unwrap();
        assert!(
            matches!(err, NetError::File(_)),
            "unexpected error: {err:?}"
        );
        assert!(received_files.lock().unwrap().is_empty());
        assert!(outbound_rx.try_recv().is_err());
        assert_eq!(std::fs::read_dir(&inbox_dir).unwrap().count(), 0);
        {
            let statuses = file_transfers.lock().unwrap();
            assert_eq!(statuses[0].transfer_id, "tr_bad_trailer");
            assert_eq!(statuses[0].state, "failed");
            assert_eq!(statuses[0].error.as_deref(), Some("sha256 mismatch"));
        }

        // 2) Matching trailer succeeds and emits computed SHA-256 in FileDone.
        let (mut writer_ok, reader_ok) = tokio::io::duplex(64 * 1024);
        let payload_ok = payload.clone();
        let sender_ok = tokio::spawn(async move {
            send_chunks_from(
                &mut writer_ok,
                &token,
                "tr_ok_trailer",
                payload_ok.len() as u64,
                0,
                &payload_ok,
            )
            .await
            .unwrap();
            send_digest_trailer(&mut writer_ok, &token, "tr_ok_trailer", &real_digest)
                .await
                .unwrap();
        });
        let (ok_cancel_flag, ok_cancel_notify) = register_file_transfer(
            &file_transfers,
            "tr_ok_trailer",
            "good.bin",
            payload.len() as u64,
        );
        let offer_ok = PendingFileOffer {
            file_name: "good.bin".into(),
            size: payload.len() as u64,
            expected_sha256: SHA256_TRAILER_PLACEHOLDER.to_string(),
            token,
            inbox_dir: inbox_dir.clone(),
            sha256_trailer: true,
            created_at: Instant::now(),
            cancel_flag: ok_cancel_flag,
            cancel_notify: ok_cancel_notify,
        };
        receive_file_from_stream(reader_ok, "tr_ok_trailer".into(), offer_ok, ctx)
            .await
            .unwrap();
        sender_ok.await.unwrap();

        let rec = received_files.lock().unwrap().pop_front().unwrap();
        assert_eq!(rec.id, "tr_ok_trailer");
        assert_eq!(rec.name, "good.bin");
        assert_eq!(std::fs::read(&rec.path).unwrap(), payload);
        {
            let statuses = file_transfers.lock().unwrap();
            let st = statuses
                .iter()
                .find(|s| s.transfer_id == "tr_ok_trailer")
                .unwrap();
            assert_eq!(st.state, "completed");
            assert_eq!(st.bytes_received, payload.len() as u64);
            assert_eq!(st.total_bytes, payload.len() as u64);
            assert_eq!(st.error, None);
        }

        let frame = outbound_rx.try_recv().unwrap();
        assert_eq!(frame.ty, TYPE_FILE_DONE);
        let done = FileDone::from_payload(&frame.payload).unwrap();
        assert_eq!(done.transfer_id, "tr_ok_trailer");
        assert_eq!(done.sha256, hex_lower(&real_digest));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compute_rtt_ms_handles_valid_skew_and_bounds() {
        assert_eq!(compute_rtt_ms(0, 1_700_000_000_000), None);
        assert_eq!(compute_rtt_ms(1000, 1000), Some(0));
        assert_eq!(compute_rtt_ms(1000, 1042), Some(42));
        assert_eq!(compute_rtt_ms(1000, 1000 + MAX_RTT_SAMPLE_MS), Some(60_000));
        // Backwards clock skew
        assert_eq!(compute_rtt_ms(2000, 1999), None);
        // Outlier beyond liveness horizon
        assert_eq!(compute_rtt_ms(1000, 1000 + MAX_RTT_SAMPLE_MS + 1), None);
    }

    #[tokio::test]
    async fn network_changed_wakes_reconnect_backoff_immediately() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-net-wakeup-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let client = AndroidClient::load_or_create(&dir, "NetWakeupTest").unwrap();

        // Bind an ephemeral address, accept once after failing so we can observe quick wakeup.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);

        let handle = client.start(addr, None, false);
        assert_eq!(handle.rtt_ms(), -1);
        assert_eq!(handle.file_transfers_json(), "[]");
        assert!(!handle.cancel_file_transfer("nonexistent"));

        // Let the loop fail a couple times so backoff grows well above RECONNECT_MIN (250ms -> 500ms -> 1s).
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(!handle.network_changed.load(Ordering::Acquire));

        // Bind a real TCP listener on the same port and trigger on_network_changed().
        // Re-binding the exact closed port may not always succeed if OS reused it, so test flag+notify wakeup directly
        // AND confirm on_network_changed() clears backoff without panicking or delaying stop().
        handle.on_network_changed();
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Worker should have consumed network_changed promptly out of its sleep.
        let t0 = Instant::now();
        handle.stop();
        assert!(t0.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_transfer_progress_and_midstream_cancel_removes_part_file() {
        use tetherly_core::hex_sha256;
        use tetherly_net::filechan::send_chunks_from;

        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-file-cancel-unit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let inbox_dir = dir.join("inbox");

        // 3 chunks (2 * 64 KiB + 512 bytes) so progress advances chunk-by-chunk.
        let total = 2 * 64 * 1024 + 512;
        let payload: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        let sha = hex_sha256(&payload);
        let token = [0x77u8; 32];

        let received_files = Arc::new(Mutex::new(VecDeque::new()));
        let file_transfers = Arc::new(Mutex::new(VecDeque::new()));
        let (outbound_tx, mut outbound_rx) = mpsc::channel(8);
        let ctx = FileTransferContext {
            received_files: received_files.clone(),
            file_transfers: file_transfers.clone(),
            outbound_tx,
            stop: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(tokio::sync::Notify::new()),
            rx_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_RX)),
        };

        let tid = "tr_cancel_mid".to_string();
        let (cancel_flag, cancel_notify) =
            register_file_transfer(&file_transfers, &tid, "big.bin", total as u64);
        let offer = PendingFileOffer {
            file_name: "big.bin".into(),
            size: total as u64,
            expected_sha256: sha,
            token,
            inbox_dir: inbox_dir.clone(),
            sha256_trailer: false,
            created_at: Instant::now(),
            cancel_flag: cancel_flag.clone(),
            cancel_notify: cancel_notify.clone(),
        };

        let (mut writer, reader) = tokio::io::duplex(256 * 1024);
        let first_chunk_len = 64 * 1024;
        let first_part = payload[..first_chunk_len].to_vec();
        let sender = tokio::spawn(async move {
            // Send header + chunk 1 only, then hold stream open simulating slow transfer.
            use tetherly_crypto::{counter_nonce, FileCipher};
            use tetherly_net::filechan::FILE_MAGIC_V2;
            writer.write_all(&FILE_MAGIC_V2).await.unwrap();
            let write_lp = |buf: &[u8]| {
                let mut v = Vec::with_capacity(4 + buf.len());
                v.extend_from_slice(&(buf.len() as u32).to_be_bytes());
                v.extend_from_slice(buf);
                v
            };
            writer.write_all(&write_lp(b"tr_cancel_mid")).await.unwrap();
            writer
                .write_all(&write_lp(&(total as u64).to_be_bytes()))
                .await
                .unwrap();
            writer
                .write_all(&write_lp(&0u64.to_be_bytes()))
                .await
                .unwrap();

            let cipher = FileCipher::new(&token);
            let mut aad = Vec::with_capacity(b"tr_cancel_mid".len() + 8);
            aad.extend_from_slice(b"tr_cancel_mid");
            aad.extend_from_slice(&0u64.to_le_bytes());
            let mut ct = Vec::new();
            cipher
                .seal_append(&counter_nonce(1), &aad, &first_part, &mut ct)
                .unwrap();
            writer.write_all(&write_lp(&ct)).await.unwrap();
            writer.flush().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let rx_task = tokio::spawn(receive_file_from_stream(reader, tid.clone(), offer, ctx));

        // Wait for chunk 1 progress to be reported.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let progress = {
                let g = file_transfers.lock().unwrap();
                g[0].bytes_received
            };
            if progress >= first_chunk_len as u64 {
                assert_eq!(file_transfers.lock().unwrap()[0].state, "receiving");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for chunk 1 progress"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Cancel mid-transfer.
        cancel_flag.store(true, Ordering::Release);
        cancel_notify.notify_waiters();
        let rx_err = rx_task.await.unwrap().unwrap_err();
        assert!(matches!(rx_err, NetError::File(_)), "got {rx_err:?}");
        sender.abort();

        {
            let g = file_transfers.lock().unwrap();
            assert_eq!(g[0].state, "cancelled");
            assert_eq!(g[0].error, None);
        }
        assert!(received_files.lock().unwrap().is_empty());
        assert!(outbound_rx.try_recv().is_err());
        assert_eq!(
            std::fs::read_dir(&inbox_dir).unwrap().count(),
            0,
            "cancelled transfer must remove incomplete .part file"
        );

        // Also test multi-chunk full completion progress with send_chunks_from.
        let (mut w_ok, r_ok) = tokio::io::duplex(256 * 1024);
        let payload_ok = payload.clone();
        let sha_ok = hex_sha256(&payload_ok);
        let tid_ok = "tr_progress_ok".to_string();
        let send_ok = tokio::spawn(async move {
            send_chunks_from(
                &mut w_ok,
                &token,
                "tr_progress_ok",
                total as u64,
                0,
                &payload_ok,
            )
            .await
            .unwrap();
        });
        let (cf_ok, cn_ok) =
            register_file_transfer(&file_transfers, &tid_ok, "full.bin", total as u64);
        let offer_ok = PendingFileOffer {
            file_name: "full.bin".into(),
            size: total as u64,
            expected_sha256: sha_ok,
            token,
            inbox_dir: inbox_dir.clone(),
            sha256_trailer: false,
            created_at: Instant::now(),
            cancel_flag: cf_ok,
            cancel_notify: cn_ok,
        };
        let (tx2, _rx2) = mpsc::channel(8);
        let ctx2 = FileTransferContext {
            received_files: received_files.clone(),
            file_transfers: file_transfers.clone(),
            outbound_tx: tx2,
            stop: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(tokio::sync::Notify::new()),
            rx_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_RX)),
        };
        receive_file_from_stream(r_ok, tid_ok.clone(), offer_ok, ctx2)
            .await
            .unwrap();
        send_ok.await.unwrap();
        {
            let g = file_transfers.lock().unwrap();
            let st = g.iter().find(|t| t.transfer_id == tid_ok).unwrap();
            assert_eq!(st.state, "completed");
            assert_eq!(st.bytes_received, total as u64);
            assert_eq!(st.total_bytes, total as u64);
            assert_eq!(st.error, None);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_caps_ports_parses_zero_fileport_without_breaking_screen_or_input() {
        let mut ports = PeerPorts::default();
        assert_eq!(ports.file_port, FILE_PORT);
        apply_caps_ports(
            &mut ports,
            &[
                "screenport=0".into(),
                "inputport=46001".into(),
                "fileport=0".into(),
            ],
        );
        assert_eq!(ports.screen_port, SCREEN_PORT);
        assert_eq!(ports.input_port, 46001);
        assert_eq!(ports.file_port, 0);

        apply_caps_ports(&mut ports, &["fileport=45818".into()]);
        assert_eq!(ports.file_port, 45818);
    }

    #[tokio::test]
    async fn inbound_probe_bad_header_or_mac_preserves_pending_offer() {
        use tetherly_core::hex_sha256;
        use tetherly_net::filechan::{send_chunks_from, FILE_MAGIC_V2};

        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-probe-guard-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let inbox_dir = dir.join("inbox");
        let payload = b"secret-inbound-file-payload".to_vec();
        let sha = hex_sha256(&payload);
        let token = [0x33u8; 32];
        let tid = "tr_probe_guard".to_string();

        let received_files = Arc::new(Mutex::new(VecDeque::new()));
        let file_transfers = Arc::new(Mutex::new(VecDeque::new()));
        let pending_files = Arc::new(Mutex::new(HashMap::new()));
        let (outbound_tx, _outbound_rx) = mpsc::channel(8);
        let ctx = FileTransferContext {
            received_files: received_files.clone(),
            file_transfers: file_transfers.clone(),
            outbound_tx,
            stop: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(tokio::sync::Notify::new()),
            rx_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_RX)),
        };

        let (cancel_flag, cancel_notify) =
            register_file_transfer(&file_transfers, &tid, "secret.bin", payload.len() as u64);
        pending_files.lock().unwrap().insert(
            tid.clone(),
            PendingFileOffer {
                file_name: "secret.bin".into(),
                size: payload.len() as u64,
                expected_sha256: sha,
                token,
                inbox_dir: inbox_dir.clone(),
                sha256_trailer: false,
                created_at: Instant::now(),
                cancel_flag,
                cancel_notify,
            },
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let write_lp = |buf: &[u8]| {
            let mut v = Vec::with_capacity(4 + buf.len());
            v.extend_from_slice(&(buf.len() as u32).to_be_bytes());
            v.extend_from_slice(buf);
            v
        };

        // 1) Probe with wrong size must fail without removing pending offer.
        let srv1 = listener.accept();
        let cli1 = async {
            let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            c.write_all(&FILE_MAGIC_V2).await.unwrap();
            c.write_all(&write_lp(tid.as_bytes())).await.unwrap();
            c.write_all(&write_lp(&(payload.len() as u64 + 1).to_be_bytes()))
                .await
                .unwrap();
            c.write_all(&write_lp(&0u64.to_be_bytes())).await.unwrap();
        };
        let (acc1, _) = tokio::join!(srv1, cli1);
        let err1 = handle_inbound_file_stream(acc1.unwrap().0, pending_files.clone(), ctx.clone())
            .await
            .unwrap_err();
        assert!(matches!(err1, NetError::Handshake));
        assert!(pending_files.lock().unwrap().contains_key(&tid));
        assert_eq!(file_transfers.lock().unwrap()[0].state, "receiving");

        // 2) Probe with forged AEAD ciphertext must fail without removing pending offer.
        let srv2 = listener.accept();
        let cli2 = async {
            let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            c.write_all(&FILE_MAGIC_V2).await.unwrap();
            c.write_all(&write_lp(tid.as_bytes())).await.unwrap();
            c.write_all(&write_lp(&(payload.len() as u64).to_be_bytes()))
                .await
                .unwrap();
            c.write_all(&write_lp(&0u64.to_be_bytes())).await.unwrap();
            c.write_all(&write_lp(&[0x55u8; 40])).await.unwrap();
        };
        let (acc2, _) = tokio::join!(srv2, cli2);
        let err2 = handle_inbound_file_stream(acc2.unwrap().0, pending_files.clone(), ctx.clone())
            .await
            .unwrap_err();
        assert!(
            pending_files.lock().unwrap().contains_key(&tid),
            "got {err2:?}"
        );
        assert_eq!(file_transfers.lock().unwrap()[0].state, "receiving");

        // 3) Real authenticated peer stream immediately following succeeds.
        let srv3 = listener.accept();
        let payload_srv = payload.clone();
        let cli3 = async move {
            let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            send_chunks_from(
                &mut c,
                &token,
                "tr_probe_guard",
                payload_srv.len() as u64,
                0,
                &payload_srv,
            )
            .await
            .unwrap();
        };
        let (acc3, _) = tokio::join!(srv3, cli3);
        handle_inbound_file_stream(acc3.unwrap().0, pending_files.clone(), ctx.clone())
            .await
            .unwrap();
        assert!(!pending_files.lock().unwrap().contains_key(&tid));
        assert_eq!(file_transfers.lock().unwrap()[0].state, "completed");
        assert_eq!(received_files.lock().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_test_worker_and_handle(
        dir: &Path,
        rt_handle: tokio::runtime::Handle,
    ) -> (Worker, SessionHandle, mpsc::Receiver<InnerFrame>) {
        let (outbound_tx, outbound_rx) = mpsc::channel::<InnerFrame>(OUTBOUND_QUEUE_CAP);
        let state = Arc::new(Mutex::new(Inner::Idle));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_notify = Arc::new(tokio::sync::Notify::new());
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let clips = Arc::new(Mutex::new(Vec::new()));
        let received_files = Arc::new(Mutex::new(VecDeque::new()));
        let file_transfers = Arc::new(Mutex::new(VecDeque::new()));
        let pending_files = Arc::new(Mutex::new(HashMap::new()));
        let pending_out = Arc::new(Mutex::new(HashMap::new()));
        let file_rx_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_RX));
        let file_tx_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_TX));
        let handoffs = Arc::new(Mutex::new(VecDeque::new()));
        let latest_media_state = Arc::new(Mutex::new(None));
        let locate_events = Arc::new(Mutex::new(VecDeque::new()));
        let active_remote_sessions = Arc::new(Mutex::new(Vec::new()));
        let pull_mirror_requests = Arc::new(Mutex::new(Vec::new()));
        let remote_resps = Arc::new(Mutex::new(VecDeque::new()));
        let remote_resp_notify = Arc::new(tokio::sync::Notify::new());
        let remote_closes = Arc::new(Mutex::new(VecDeque::new()));
        let remote_close_notify = Arc::new(tokio::sync::Notify::new());
        let active_addr = Arc::new(Mutex::new(None));
        let active_route = Arc::new(Mutex::new(None));
        let peer_ports = Arc::new(Mutex::new(PeerPorts::default()));
        let peer_caps = Arc::new(Mutex::new(Vec::new()));
        let peer_platform = Arc::new(Mutex::new(None));
        let rtt_ms = Arc::new(AtomicI64::new(-1));
        let control_epoch = Arc::new(AtomicU64::new(0));
        let session_drop_notify = Arc::new(tokio::sync::Notify::new());
        let subchannel_epoch = Arc::new(AtomicU64::new(0));
        let subchannel_reset_notify = Arc::new(tokio::sync::Notify::new());
        let media_volume_pct = Arc::new(AtomicU8::new(DEFAULT_MEDIA_VOLUME_PCT));
        let network_changed = Arc::new(AtomicBool::new(false));
        let network_notify = Arc::new(tokio::sync::Notify::new());
        let promote_notify = Arc::new(tokio::sync::Notify::new());
        let id = Arc::new(Identity::from_secrets([0x21; 32], [0x22; 32]));
        let trust = Arc::new(Mutex::new(MemoryTrustStore::default()));
        let name = Arc::new("Phone".to_string());
        let platform = Arc::new("android".to_string());

        let handle = SessionHandle {
            outbound_tx: outbound_tx.clone(),
            inbox: inbox.clone(),
            clips: clips.clone(),
            clip_seq: Arc::new(AtomicU64::new(0)),
            received_files: received_files.clone(),
            file_transfers: file_transfers.clone(),
            pending_files: pending_files.clone(),
            pending_out: pending_out.clone(),
            file_tx_sem: file_tx_sem.clone(),
            handoffs: handoffs.clone(),
            latest_media_state: latest_media_state.clone(),
            locate_events: locate_events.clone(),
            active_remote_sessions: active_remote_sessions.clone(),
            pull_mirror_requests: pull_mirror_requests.clone(),
            remote_resps: remote_resps.clone(),
            remote_resp_notify: remote_resp_notify.clone(),
            remote_closes: remote_closes.clone(),
            remote_close_notify: remote_close_notify.clone(),
            state: state.clone(),
            active_addr: active_addr.clone(),
            active_route: active_route.clone(),
            peer_ports: peer_ports.clone(),
            peer_caps: peer_caps.clone(),
            peer_platform: peer_platform.clone(),
            rtt_ms: rtt_ms.clone(),
            control_epoch: control_epoch.clone(),
            session_drop_notify: session_drop_notify.clone(),
            subchannel_epoch: subchannel_epoch.clone(),
            subchannel_reset_notify: subchannel_reset_notify.clone(),
            media_volume_pct: media_volume_pct.clone(),
            network_changed: network_changed.clone(),
            network_notify: network_notify.clone(),
            promote_notify: promote_notify.clone(),
            identity: id.clone(),
            trust: trust.clone(),
            device_name: name.clone(),
            platform: platform.clone(),
            runtime: rt_handle,
            stop: stop.clone(),
            stop_notify: stop_notify.clone(),
        };

        let worker = Worker {
            identity: id,
            data_dir: dir.to_path_buf(),
            host_id: None,
            name,
            platform,
            trust,
            addrs: Vec::new(),
            relay: None,
            pin: None,
            once: true,
            state,
            active_addr,
            active_route,
            peer_ports,
            peer_caps,
            peer_platform,
            rtt_ms,
            control_epoch,
            session_drop_notify,
            subchannel_epoch,
            subchannel_reset_notify,
            media_volume_pct,
            network_changed,
            network_notify,
            stop,
            stop_notify,
            outbound_tx,
            inbox,
            clips,
            received_files,
            file_transfers,
            pull_mirror_requests,
            remote_resps,
            remote_resp_notify,
            remote_closes,
            remote_close_notify,
            bound_file_port: Arc::new(Mutex::new(None)),
            pending_files,
            pending_out,
            file_rx_sem,
            file_tx_sem,
            handoffs,
            latest_media_state,
            locate_events,
            active_remote_sessions,
            remote_hb_seq: Arc::new(AtomicU64::new(0)),
            learned_lan_addrs: Arc::new(Mutex::new(Vec::new())),
            preferred_direct_addr: Arc::new(Mutex::new(None)),
            promote_notify,
            promote_requested: Arc::new(AtomicBool::new(false)),
        };

        (worker, handle, outbound_rx)
    }

    #[tokio::test]
    async fn expired_or_evicted_pending_file_offer_transitions_to_failed() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-pending-fail-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (worker, _handle, mut outbound_rx) =
            make_test_worker_and_handle(&dir, tokio::runtime::Handle::current());
        let file_transfers = worker.file_transfers.clone();
        let pending_files = worker.pending_files.clone();
        let pending_out = worker.pending_out.clone();

        // 1) Fill PENDING_FILE_MAX entries, then register one more pending offer so
        // the oldest offer (`tr_evict_0`) is evicted and marked failed in file_transfers.
        for i in 0..PENDING_FILE_MAX {
            let tid = format!("tr_evict_{i}");
            let (cf, cn) = register_file_transfer(&file_transfers, &tid, "f.bin", 10);
            worker.register_pending_file(
                tid,
                PendingFileOffer {
                    file_name: "f.bin".into(),
                    size: 10,
                    expected_sha256: "00".repeat(32),
                    token: [0u8; 32],
                    inbox_dir: dir.join("inbox"),
                    sha256_trailer: false,
                    created_at: Instant::now() + Duration::from_millis(i as u64),
                    cancel_flag: cf,
                    cancel_notify: cn,
                },
            );
        }
        worker.register_pending_file(
            "tr_evict_extra".to_string(),
            PendingFileOffer {
                file_name: "extra.bin".into(),
                size: 10,
                expected_sha256: "00".repeat(32),
                token: [0u8; 32],
                inbox_dir: dir.join("inbox"),
                sha256_trailer: false,
                created_at: Instant::now() + Duration::from_millis(PENDING_FILE_MAX as u64),
                cancel_flag: Arc::new(AtomicBool::new(false)),
                cancel_notify: Arc::new(tokio::sync::Notify::new()),
            },
        );
        {
            let g = file_transfers.lock().unwrap();
            let ev0 = g.iter().find(|t| t.transfer_id == "tr_evict_0").unwrap();
            assert_eq!(ev0.state, "failed");
            assert_eq!(ev0.error.as_deref(), Some("offer evicted"));
        }

        // 2) Insert expired inbound & outbound offers -> prune marks both failed ("offer expired")
        //    and emits FileReject for the expired outbound offer.
        let tid_exp = "tr_expired_unit".to_string();
        let (cf_e, cn_e) = register_file_transfer(&file_transfers, &tid_exp, "exp.bin", 10);
        pending_files.lock().unwrap().insert(
            tid_exp.clone(),
            PendingFileOffer {
                file_name: "exp.bin".into(),
                size: 10,
                expected_sha256: "11".repeat(32),
                token: [0u8; 32],
                inbox_dir: dir.join("inbox"),
                sha256_trailer: false,
                created_at: Instant::now() - Duration::from_millis(FILE_TOKEN_TTL_MS + 1000),
                cancel_flag: cf_e,
                cancel_notify: cn_e,
            },
        );
        let tid_out_exp = "tr_out_expired_unit".to_string();
        let (cf_oe, cn_oe) =
            register_outbound_file_transfer(&file_transfers, &tid_out_exp, "out_exp.bin", 10);
        pending_out.lock().unwrap().insert(
            tid_out_exp.clone(),
            PendingOutboundFile {
                path: dir.join("out_exp.bin"),
                size: 10,
                digest_bytes: [0u8; 32],
                sha256_trailer: false,
                created_at: Instant::now() - Duration::from_millis(FILE_TOKEN_TTL_MS + 1000),
                cancel_flag: cf_oe,
                cancel_notify: cn_oe,
            },
        );
        worker.prune_expired_pending_files();
        {
            let g = file_transfers.lock().unwrap();
            let exp_st = g.iter().find(|t| t.transfer_id == tid_exp).unwrap();
            assert_eq!(exp_st.state, "failed");
            assert_eq!(exp_st.error.as_deref(), Some("offer expired"));
            let out_exp_st = g.iter().find(|t| t.transfer_id == tid_out_exp).unwrap();
            assert_eq!(out_exp_st.state, "failed");
            assert_eq!(out_exp_st.error.as_deref(), Some("offer expired"));
        }
        assert!(!pending_files.lock().unwrap().contains_key(&tid_exp));
        assert!(!pending_out.lock().unwrap().contains_key(&tid_out_exp));
        let rej_frame = outbound_rx
            .try_recv()
            .expect("expected outbound FileReject");
        assert_eq!(rej_frame.ty, TYPE_FILE_REJECT);
        let rej_dec = FileDecision::from_payload(&rej_frame.payload).unwrap();
        assert_eq!(rej_dec.transfer_id, tid_out_exp);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finish_transfer_error_or_cancelled_preserves_terminal_states() {
        let transfers = Mutex::new(VecDeque::new());

        // Race 1: already "completed" must NOT be overwritten by late abort error or cancel.
        let (cf_done, _) = register_outbound_file_transfer(&transfers, "tr_done", "a.bin", 10);
        {
            let mut g = transfers.lock().unwrap();
            g[0].state = "completed".to_string();
            g[0].bytes_transferred = 10;
        }
        finish_transfer_error_or_cancelled(&transfers, "tr_done", &cf_done, "session disconnected");
        cf_done.store(true, Ordering::Release);
        finish_transfer_error_or_cancelled(&transfers, "tr_done", &cf_done, "cancelled");
        {
            let g = transfers.lock().unwrap();
            assert_eq!(g[0].state, "completed");
            assert_eq!(g[0].error, None);
        }

        // Race 2: already "failed" ("rejected by peer") must NOT be overwritten.
        let (cf_fail, _) = register_outbound_file_transfer(&transfers, "tr_fail", "b.bin", 10);
        {
            let mut g = transfers.lock().unwrap();
            let entry = g.iter_mut().find(|t| t.transfer_id == "tr_fail").unwrap();
            entry.state = "failed".to_string();
            entry.error = Some("rejected by peer".to_string());
        }
        finish_transfer_error_or_cancelled(&transfers, "tr_fail", &cf_fail, "session disconnected");
        {
            let g = transfers.lock().unwrap();
            let entry = g.iter().find(|t| t.transfer_id == "tr_fail").unwrap();
            assert_eq!(entry.state, "failed");
            assert_eq!(entry.error.as_deref(), Some("rejected by peer"));
        }

        // Race 3: already "cancelled" must NOT be overwritten by abort error.
        let (cf_can, _) = register_outbound_file_transfer(&transfers, "tr_can", "c.bin", 10);
        mark_file_transfer_cancelled(&transfers, "tr_can");
        finish_transfer_error_or_cancelled(&transfers, "tr_can", &cf_can, "session disconnected");
        {
            let g = transfers.lock().unwrap();
            let entry = g.iter().find(|t| t.transfer_id == "tr_can").unwrap();
            assert_eq!(entry.state, "cancelled");
            assert_eq!(entry.error, None);
        }
    }

    #[tokio::test]
    async fn network_change_preserves_control_epoch_and_bumps_subchannel_epoch() {
        let dir = std::env::temp_dir().join(format!("tetherly-android-a4-{}", std::process::id()));
        let (_worker, handle, _rx) =
            make_test_worker_and_handle(&dir, tokio::runtime::Handle::current());
        let c0 = handle.control_epoch();
        let s0 = handle.subchannel_epoch();
        let reset_notify = handle.subchannel_reset_notify();
        let reset_fut = reset_notify.notified();
        tokio::pin!(reset_fut);
        reset_fut.as_mut().enable();

        handle.on_network_changed();
        assert_eq!(handle.control_epoch(), c0);
        assert_eq!(handle.subchannel_epoch(), s0 + 1);
        tokio::time::timeout(Duration::from_millis(200), reset_fut)
            .await
            .expect("subchannel_reset_notify should wake on network change");
    }

    #[tokio::test]
    async fn outbound_file_done_wait_times_out_or_completes_and_tx_drain_runs() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-a2-a5-done-{}",
            std::process::id()
        ));
        let (worker, handle, _rx) =
            make_test_worker_and_handle(&dir, tokio::runtime::Handle::current());
        assert_eq!(
            worker.file_tx_sem.available_permits(),
            MAX_CONCURRENT_FILE_TX
        );
        worker.drain_file_transfers_on_shutdown().await;

        // Timeout case: stays sending without FileDone -> transitions to "failed".
        let (cf_t, cn_t) =
            register_outbound_file_transfer(&worker.file_transfers, "tr_wait_to", "to.bin", 42);
        wait_outbound_file_done(
            &worker.file_transfers,
            "tr_wait_to",
            &cf_t,
            &cn_t,
            &worker.stop,
            &worker.stop_notify,
            &worker.control_epoch,
            0,
            &worker.session_drop_notify,
            Duration::from_millis(30),
        )
        .await;
        {
            let g = worker.file_transfers.lock().unwrap();
            let st = g.iter().find(|t| t.transfer_id == "tr_wait_to").unwrap();
            assert_eq!(st.state, "failed");
            assert_eq!(st.error.as_deref(), Some("peer file completion timeout"));
        }

        // FileDone wakeup case: handle_outbound_file_done wakes waiter promptly as "completed".
        let (cf_ok, cn_ok) =
            register_outbound_file_transfer(&worker.file_transfers, "tr_wait_ok", "ok.bin", 42);
        let ft_bg = worker.file_transfers.clone();
        let cn_bg = cn_ok.clone();
        let stop_bg = worker.stop.clone();
        let stop_n_bg = worker.stop_notify.clone();
        let ep_bg = worker.control_epoch.clone();
        let drop_bg = worker.session_drop_notify.clone();
        let wait_task = tokio::spawn(async move {
            wait_outbound_file_done(
                &ft_bg,
                "tr_wait_ok",
                &cf_ok,
                &cn_bg,
                &stop_bg,
                &stop_n_bg,
                &ep_bg,
                0,
                &drop_bg,
                Duration::from_secs(5),
            )
            .await;
        });
        tokio::time::sleep(Duration::from_millis(15)).await;
        worker.handle_outbound_file_done("tr_wait_ok");
        tokio::time::timeout(Duration::from_millis(300), wait_task)
            .await
            .expect("FileDone should wake wait task immediately")
            .unwrap();
        let arr: Vec<serde_json::Value> =
            serde_json::from_str(&handle.file_transfers_json()).unwrap();
        let st_ok = arr
            .iter()
            .find(|t| t["transfer_id"] == "tr_wait_ok")
            .unwrap();
        assert_eq!(st_ok["state"], "completed");
        assert_eq!(st_ok["bytes_transferred"], 42);

        // Cancel on inbound transfer sends FileReject as well.
        *worker.state.lock().unwrap() = Inner::Connected(DeviceId::from_id_pk(&[1u8; 32]));
        register_file_transfer(&worker.file_transfers, "tr_in_can", "in.bin", 10);
        let mut rx_in = _rx;
        assert!(handle.cancel_file_transfer("tr_in_can"));
        let rej = rx_in.try_recv().expect("inbound cancel emits FileReject");
        assert_eq!(rej.ty, TYPE_FILE_REJECT);
        assert_eq!(
            FileDecision::from_payload(&rej.payload)
                .unwrap()
                .transfer_id,
            "tr_in_can"
        );
    }

    #[tokio::test]
    async fn desktop_to_mobile_handoff_media_locate_queues_and_disconnect_clearing() {
        use tetherly_core::media::PlaybackState;

        let dir =
            std::env::temp_dir().join(format!("tetherly-android-track-c-{}", std::process::id()));
        let (worker, handle, mut outbound_rx) =
            make_test_worker_and_handle(&dir, tokio::runtime::Handle::current());

        assert_eq!(handle.take_handoffs_json(), "[]");
        assert_eq!(handle.media_state_json(), "");
        assert_eq!(handle.take_locate_events_json(), "[]");

        // Unsafe URL scheme rejected; valid https accepted + bounded queue capped at HANDOFF_QUEUE_MAX.
        worker.push_handoff(
            ResourceHandoffFrame::new("bad-1", "javascript:alert(1)", "bad", true, 10).unwrap_or(
                ResourceHandoffFrame {
                    id: "bad-1".into(),
                    url: "javascript:alert(1)".into(),
                    title: "bad".into(),
                    auto_open_requested: true,
                    timestamp_ms: 10,
                },
            ),
        );
        worker.push_handoff(ResourceHandoffFrame {
            id: "bad-2".into(),
            url: "tetherly://pair?pin=12345678".into(),
            title: "internal".into(),
            auto_open_requested: true,
            timestamp_ms: 11,
        });
        assert_eq!(handle.take_handoffs_json(), "[]");

        for i in 0..=HANDOFF_QUEUE_MAX {
            worker.push_handoff(
                ResourceHandoffFrame::new(
                    format!("ho-{i}"),
                    format!("https://example.com/{i}"),
                    format!("Title {i}"),
                    i % 2 == 0,
                    1000 + i as u64,
                )
                .unwrap(),
            );
        }
        let handoffs: Vec<serde_json::Value> =
            serde_json::from_str(&handle.take_handoffs_json()).unwrap();
        assert_eq!(handoffs.len(), HANDOFF_QUEUE_MAX);
        assert_eq!(handoffs[0]["id"], "ho-1");
        assert_eq!(
            handoffs[HANDOFF_QUEUE_MAX - 1]["id"],
            format!("ho-{HANDOFF_QUEUE_MAX}")
        );
        assert_eq!(
            handoffs[HANDOFF_QUEUE_MAX - 1]["url"],
            format!("https://example.com/{HANDOFF_QUEUE_MAX}")
        );
        assert_eq!(handle.take_handoffs_json(), "[]");

        // Media state updates volume & maps JSON fields cleanly.
        let media = MediaStateFrame {
            player_id: "spotify".into(),
            state: PlaybackState::Playing,
            title: "Track One".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            position_ms: 12_000,
            duration_ms: 180_000,
            volume_percent: 73,
            muted: false,
            can_play: false,
            can_pause: true,
            can_go_next: true,
            can_go_previous: false,
            can_seek: true,
            timestamp_ms: 555_000,
        };
        worker.push_media_state(media);
        assert_eq!(worker.media_volume_pct.load(Ordering::Acquire), 73);
        let mjson: serde_json::Value = serde_json::from_str(&handle.media_state_json()).unwrap();
        assert_eq!(mjson["player_id"], "spotify");
        assert_eq!(mjson["state"], "playing");
        assert_eq!(mjson["can_play_pause"], true);
        assert_eq!(mjson["can_next"], true);
        assert_eq!(mjson["can_previous"], false);
        assert_eq!(mjson["can_seek"], true);
        assert_eq!(mjson["updated_ms"], 555_000);
        assert_eq!(mjson["volume_percent"], 73);

        // Locate request & stop bounded queue capped at LOCATE_EVENT_QUEUE_MAX.
        for i in 0..=LOCATE_EVENT_QUEUE_MAX {
            worker.push_locate_event(LocateEvent::Start {
                request_id: format!("loc-{i}"),
                duration_secs: 30,
                override_silent: true,
                message: format!("Ring {i}"),
                received_ms: 200 + i as u64,
            });
        }
        worker.push_locate_event(LocateEvent::Stop {
            request_id: format!("loc-{LOCATE_EVENT_QUEUE_MAX}"),
            received_ms: 999,
        });
        let locates: Vec<serde_json::Value> =
            serde_json::from_str(&handle.take_locate_events_json()).unwrap();
        assert_eq!(locates.len(), LOCATE_EVENT_QUEUE_MAX);
        assert_eq!(locates[0]["request_id"], "loc-2");
        assert_eq!(locates[LOCATE_EVENT_QUEUE_MAX - 1]["kind"], "stop");
        assert_eq!(handle.take_locate_events_json(), "[]");

        // Re-populate and verify cleanup_on_session_drop clears everything.
        worker.push_handoff(
            ResourceHandoffFrame::new("ho-drop", "https://example.org", "Org", false, 42).unwrap(),
        );
        worker.push_locate_event(LocateEvent::Start {
            request_id: "loc-drop".into(),
            duration_secs: 15,
            override_silent: false,
            message: "Find".into(),
            received_ms: 42,
        });
        let _hb = handle.enter_remote_session("rd-1");
        assert!(!worker.active_remote_sessions.lock().unwrap().is_empty());
        worker.cleanup_on_session_drop(&mut outbound_rx);
        assert_eq!(handle.take_handoffs_json(), "[]");
        assert_eq!(handle.media_state_json(), "");
        assert_eq!(handle.take_locate_events_json(), "[]");
        assert_eq!(
            worker.media_volume_pct.load(Ordering::Acquire),
            DEFAULT_MEDIA_VOLUME_PCT
        );
        assert!(worker.active_remote_sessions.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn upload_outbound_file_keeps_stream_open_until_file_done() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-upload-eof-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("payload.bin");
        let payload = vec![0x5Au8; 1024];
        std::fs::write(&src_path, &payload).unwrap();

        let (worker, _handle, _rx) =
            make_test_worker_and_handle(&dir, tokio::runtime::Handle::current());
        let tid = "tr_upload_hold_eof";
        let (cf, cn) = register_outbound_file_transfer(
            &worker.file_transfers,
            tid,
            "payload.bin",
            payload.len() as u64,
        );
        let mut hasher = IncrementalSha256::new();
        hasher.update(&payload);
        let digest = hasher.finalize_bytes();
        let token = file_token(&[7u8; 32], tid.as_bytes());
        let out = PendingOutboundFile {
            path: src_path,
            size: payload.len() as u64,
            digest_bytes: digest,
            sha256_trailer: false,
            created_at: Instant::now(),
            cancel_flag: cf.clone(),
            cancel_notify: cn.clone(),
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept_fut = listener.accept();
        let upload_fut = upload_outbound_file(
            ActiveRoute::Direct(addr),
            addr.port(),
            tid.to_string(),
            out,
            token,
            0,
            worker.file_transfers.clone(),
            worker.stop.clone(),
            worker.stop_notify.clone(),
            worker.control_epoch.clone(),
            worker.session_drop_notify.clone(),
            0,
        );
        let ((mut srv, _), mut data_stream) =
            tokio::try_join!(async { accept_fut.await.map_err(NetError::Io) }, upload_fut)
                .expect("upload_outbound_file should succeed and return open stream");

        let (hdr_id, total, start) = read_header_with_timeout(&mut srv, FILE_HEADER_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(hdr_id, tid);
        assert_eq!(total, payload.len() as u64);
        assert_eq!(start, 0);
        let mut out_bytes = Vec::new();
        let rx_digest = tetherly_net::filechan::recv_chunks_after_header(
            &mut srv,
            &token,
            tid,
            total,
            start,
            FILE_MAX,
            &mut out_bytes,
            |_chunk, _off| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(out_bytes, payload);
        assert_eq!(rx_digest, digest);

        // Stream must stay open (NOT EOF) while awaiting control-plane FileDone.
        let mut eof_probe = [0u8; 1];
        assert!(
            tokio::time::timeout(Duration::from_millis(25), srv.read(&mut eof_probe))
                .await
                .is_err(),
            "outbound data stream must remain open until FileDone arrives"
        );

        let ft_bg = worker.file_transfers.clone();
        let cf_bg = cf.clone();
        let cn_bg = cn.clone();
        let stop_bg = worker.stop.clone();
        let stop_n_bg = worker.stop_notify.clone();
        let ep_bg = worker.control_epoch.clone();
        let drop_bg = worker.session_drop_notify.clone();
        let waiter = tokio::spawn(async move {
            wait_outbound_file_done(
                &ft_bg,
                tid,
                &cf_bg,
                &cn_bg,
                &stop_bg,
                &stop_n_bg,
                &ep_bg,
                0,
                &drop_bg,
                Duration::from_secs(5),
            )
            .await;
            let _ = tokio::time::timeout(Duration::from_secs(2), data_stream.shutdown()).await;
            drop(data_stream);
        });

        worker.handle_outbound_file_done(tid);
        waiter.await.unwrap();
        let eof_after = tokio::time::timeout(Duration::from_millis(200), srv.read(&mut eof_probe))
            .await
            .expect("stream should close after FileDone")
            .unwrap();
        assert_eq!(eof_after, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
