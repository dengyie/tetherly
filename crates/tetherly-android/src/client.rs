// SPDX-License-Identifier: Apache-2.0 OR MIT
//! The Android client: dial the desktop's 45717 control port, pair with the
//! 8-digit PIN (first run) or resume the Noise IK session (afterwards), then
//! multiplex notifications, clipboard, capability updates, and remote session
//! signaling over an event-driven `tokio::select!` loop.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tetherly_core::frame::{
    decode_unix_ms, ping, pong, CapsUpdate, ClipSet, FileDecision, FileDone, FileOffer, InnerFrame,
    NotifyReply, FILE_REVERSE_PULL_MAGIC, TYPE_CAPS_UPDATE, TYPE_CLIP_SET, TYPE_FILE_OFFER,
    TYPE_NOTIFY_REPLY, TYPE_PING, TYPE_PONG, TYPE_REMOTE_SESSION_CLOSE,
    TYPE_REMOTE_SESSION_REQUEST, TYPE_REMOTE_SESSION_RESP,
};
use tetherly_core::input_tunnel::InputTunnelValidator;
use tetherly_core::liveness::Liveness;
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::{
    hex_lower, DeviceId, IncrementalSha256, NotifyPush, RemoteSessionCloseFrame,
    RemoteSessionDirection, RemoteSessionRequestFrame, RemoteSessionRespFrame, TcpLimiter,
    FILE_MAX, FILE_TOKEN_TTL_MS, SCREEN_AUDIO_CAP,
};
use tetherly_crypto::file_token;
use tetherly_crypto::identity::Identity;
use tetherly_net::filechan::{
    read_header_with_timeout, recv_chunks_to_sink, recv_digest_trailer, FILE_HEADER_TIMEOUT,
};
use tetherly_net::relay::{relay_dial, RelayChannel, RelayStream};
use tetherly_net::session::{
    dial_session, ActiveSession, SessionConfig, CONTROL_PORT, FILE_PORT, HANDSHAKE_TIMEOUT,
    INPUT_PORT, SCREEN_PORT,
};
use tetherly_net::NetError;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tracing::{info, warn};

use crate::store::{load_or_create_identity, load_trust, save_trust, StoreError};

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

#[derive(Clone)]
struct PendingFileOffer {
    file_name: String,
    size: u64,
    expected_sha256: String,
    token: [u8; 32],
    inbox_dir: PathBuf,
    sha256_trailer: bool,
    created_at: Instant,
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
    peer_platform: Arc<Mutex<Option<String>>>,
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
            trust: Arc::new(Mutex::new(trust)),
        })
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
    }

    /// Spawn the connect/reconnect loop, trying direct `addrs` first and failing over
    /// to `relay` (`TRLY1`) if direct endpoints fail or are empty.
    pub fn start_multi_with_relay(
        self,
        addrs: Vec<SocketAddr>,
        relay: Option<RelayTarget>,
        pin: Option<[u8; 8]>,
        once: bool,
    ) -> SessionHandle {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build android tokio runtime");
        let rt_handle = rt.handle().clone();

        let (outbound_tx, outbound_rx) = mpsc::channel::<InnerFrame>(OUTBOUND_QUEUE_CAP);
        let state = Arc::new(Mutex::new(Inner::Idle));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_notify = Arc::new(tokio::sync::Notify::new());
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let clips = Arc::new(Mutex::new(Vec::new()));
        let received_files = Arc::new(Mutex::new(VecDeque::new()));
        let pull_mirror_requests = Arc::new(Mutex::new(Vec::new()));
        let remote_resps = Arc::new(Mutex::new(VecDeque::new()));
        let remote_resp_notify = Arc::new(tokio::sync::Notify::new());
        let remote_closes = Arc::new(Mutex::new(VecDeque::new()));
        let remote_close_notify = Arc::new(tokio::sync::Notify::new());
        let active_addr = Arc::new(Mutex::new(None));
        let active_route = Arc::new(Mutex::new(None));
        let peer_ports = Arc::new(Mutex::new(PeerPorts::default()));
        let peer_platform = Arc::new(Mutex::new(None));
        let identity = Arc::new(self.identity);
        let device_name = Arc::new(self.name);
        let platform = Arc::new(self.platform);

        let handle = SessionHandle {
            outbound_tx: outbound_tx.clone(),
            inbox: inbox.clone(),
            clips: clips.clone(),
            clip_seq: Arc::new(AtomicU64::new(0)),
            received_files: received_files.clone(),
            pull_mirror_requests: pull_mirror_requests.clone(),
            remote_resps: remote_resps.clone(),
            remote_resp_notify: remote_resp_notify.clone(),
            remote_closes: remote_closes.clone(),
            remote_close_notify: remote_close_notify.clone(),
            state: state.clone(),
            active_addr: active_addr.clone(),
            active_route: active_route.clone(),
            peer_ports: peer_ports.clone(),
            peer_platform: peer_platform.clone(),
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
            peer_platform,
            stop,
            stop_notify,
            outbound_tx,
            inbox,
            clips,
            received_files,
            pull_mirror_requests,
            remote_resps,
            remote_resp_notify,
            remote_closes,
            remote_close_notify,
            bound_file_port: Arc::new(Mutex::new(None)),
            pending_files: Arc::new(Mutex::new(HashMap::new())),
            learned_lan_addrs: Arc::new(Mutex::new(Vec::new())),
            preferred_direct_addr: Arc::new(Mutex::new(None)),
            promote_notify: Arc::new(tokio::sync::Notify::new()),
            promote_requested: Arc::new(AtomicBool::new(false)),
        };

        std::thread::Builder::new()
            .name("tetherly-android".into())
            .spawn(move || {
                rt.block_on(worker.run_loop(outbound_rx));
            })
            .expect("spawn android session thread");
        handle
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
    if let Some(p) = parse_port_cap(caps, "fileport=") {
        ports.file_port = p;
    }
}

struct Worker {
    identity: Arc<Identity>,
    data_dir: PathBuf,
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
    peer_platform: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<tokio::sync::Notify>,
    outbound_tx: mpsc::Sender<InnerFrame>,
    inbox: Arc<Mutex<Vec<NotifyReply>>>,
    clips: Arc<Mutex<Vec<String>>>,
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    pull_mirror_requests: Arc<Mutex<Vec<RemoteSessionRequestFrame>>>,
    remote_resps: Arc<Mutex<VecDeque<RemoteSessionRespFrame>>>,
    remote_resp_notify: Arc<tokio::sync::Notify>,
    remote_closes: Arc<Mutex<VecDeque<String>>>,
    remote_close_notify: Arc<tokio::sync::Notify>,
    bound_file_port: Arc<Mutex<Option<u16>>>,
    pending_files: Arc<Mutex<HashMap<String, PendingFileOffer>>>,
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

    async fn run_loop(&self, mut outbound_rx: mpsc::Receiver<InnerFrame>) {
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
                self.received_files.clone(),
                self.outbound_tx.clone(),
                self.stop.clone(),
                self.stop_notify.clone(),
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
                    *self.active_addr.lock().unwrap_or_else(|e| e.into_inner()) = match &route {
                        ActiveRoute::Direct(sa) => Some(*sa),
                        ActiveRoute::Relayed { .. } => None,
                    };
                    *self.active_route.lock().unwrap_or_else(|e| e.into_inner()) = Some(route);
                    *self.peer_platform.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(sess.peer_hello.platform.clone());
                    {
                        let mut ports = self.peer_ports.lock().unwrap_or_else(|e| e.into_inner());
                        *ports = PeerPorts::default();
                        apply_caps_ports(&mut ports, &sess.peer_hello.caps);
                    }
                    self.promote_requested.store(false, Ordering::Release);
                    self.set(Inner::Connected(peer));
                    backoff = RECONNECT_MIN;
                    let outcome = self.serve(&mut sess, &mut outbound_rx, is_relayed).await;
                    *self.active_addr.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    *self.active_route.lock().unwrap_or_else(|e| e.into_inner()) = None;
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
            tokio::select! {
                _ = &mut stop_sleep => return,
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
        let ttl = Duration::from_millis(FILE_TOKEN_TTL_MS);
        let now = Instant::now();
        let mut guard = self.pending_files.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| now.saturating_duration_since(v.created_at) < ttl);
        if guard.len() >= PENDING_FILE_MAX {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, v)| v.created_at)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(transfer_id, offer);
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
        let use_reverse_pull = is_relayed || bound_port.is_none();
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
        let offer_ctx = PendingFileOffer {
            file_name: safe_name,
            size: total_size,
            expected_sha256: first.sha256.to_ascii_lowercase(),
            token,
            inbox_dir,
            sha256_trailer: first.sha256_trailer,
            created_at: Instant::now(),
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
                let peer_file_port = self
                    .peer_ports
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .file_port;
                let received_files = self.received_files.clone();
                let outbound_tx = self.outbound_tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = pull_file_over_route(
                        route,
                        peer_file_port,
                        tid,
                        offer_ctx,
                        received_files,
                        outbound_tx,
                    )
                    .await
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
            TYPE_PONG => {}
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
            TYPE_FILE_OFFER => match FileOffer::from_payload(&frame.payload) {
                Ok(offer) => {
                    self.handle_file_offer(sess, offer, caps_sent, is_relayed)
                        .await?
                }
                Err(e) => warn!(%e, "malformed file.offer dropped"),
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

    fn spawn_lan_promotion_probe(&self, probe_in_flight: &Arc<AtomicBool>) {
        let candidates = self.probe_candidates();
        if candidates.is_empty() {
            return;
        }
        if probe_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let in_flight = probe_in_flight.clone();
        let preferred_direct = self.preferred_direct_addr.clone();
        let promote_requested = self.promote_requested.clone();
        let promote_notify = self.promote_notify.clone();
        let stop = self.stop.clone();

        tokio::spawn(async move {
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
                if stop.load(Ordering::Acquire) {
                    break;
                }
                if let Ok(Some(sa)) = res {
                    info!(%sa, "lan/overlay probe succeeded; promoting relayed session to direct");
                    *preferred_direct.lock().unwrap_or_else(|e| e.into_inner()) = Some(sa);
                    promote_requested.store(true, Ordering::Release);
                    promote_notify.notify_one();
                    set.abort_all();
                    break;
                }
            }
            in_flight.store(false, Ordering::Release);
        });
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
        let probe_in_flight = Arc::new(AtomicBool::new(false));
        let mut caps_sent = false;
        let mut sent = 0u64;

        loop {
            let stop_notified = self.stop_notify.notified();
            tokio::pin!(stop_notified);
            stop_notified.as_mut().enable();
            if self.stop.load(Ordering::SeqCst) {
                return Ok(());
            }

            let promote_notified = self.promote_notify.notified();
            tokio::pin!(promote_notified);
            promote_notified.as_mut().enable();
            if is_relayed && self.promote_requested.load(Ordering::Acquire) {
                return Ok(());
            }

            tokio::select! {
                biased;
                _ = &mut stop_notified => {
                    return Ok(());
                }
                _ = &mut promote_notified, if is_relayed => {
                    if self.promote_requested.load(Ordering::Acquire) {
                        return Ok(());
                    }
                }
                outbound = outbound_rx.recv() => {
                    match outbound {
                        Some(frame) => {
                            sess.send_bounded(frame).await?;
                            sent += 1;
                            if self.once && sent > 0 {
                                return Ok(());
                            }
                        }
                        None => return Ok(()),
                    }
                }
                inbound = sess.recv_inner() => {
                    let frame = inbound?;
                    liveness.on_inbound(clock.monotonic_ms());
                    self.handle_inbound(sess, frame, &mut caps_sent, is_relayed)
                        .await?;
                }
                _ = lan_probe.tick(), if is_relayed => {
                    self.spawn_lan_promotion_probe(&probe_in_flight);
                }
                _ = heartbeat.tick() => {
                    let now_mono = clock.monotonic_ms();
                    if liveness.is_expired(now_mono) {
                        return Err(NetError::Timeout);
                    }
                    sess.send_bounded(ping(clock.unix_ms())).await?;
                }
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

fn spawn_file_listener(
    listener: TcpListener,
    pending_files: Arc<Mutex<HashMap<String, PendingFileOffer>>>,
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    outbound_tx: mpsc::Sender<InnerFrame>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<tokio::sync::Notify>,
) {
    let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_RX));
    tokio::spawn(async move {
        loop {
            let stop_fut = stop_notify.notified();
            tokio::pin!(stop_fut);
            stop_fut.as_mut().enable();
            if stop.load(Ordering::Acquire) {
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
                    let received = received_files.clone();
                    let tx = outbound_tx.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        if let Err(e) = handle_inbound_file_stream(stream, pending, received, tx).await {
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
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    outbound_tx: mpsc::Sender<InnerFrame>,
) -> Result<(), NetError> {
    let mut stream = match route {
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
            stream
        }
        ActiveRoute::Direct(control_addr) => {
            let target = SocketAddr::new(control_addr.ip(), peer_file_port);
            let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target))
                .await
                .map_err(|_| NetError::Timeout)??;
            let _ = stream.set_nodelay(true);
            RelayStream::Plain(stream)
        }
    };

    let tid_bytes = transfer_id.as_bytes();
    let tid_len = u16::try_from(tid_bytes.len()).map_err(|_| NetError::Handshake)?;
    let mut req = Vec::with_capacity(4 + 32 + 2 + tid_bytes.len() + 8);
    req.extend_from_slice(&FILE_REVERSE_PULL_MAGIC);
    req.extend_from_slice(&offer.token);
    req.extend_from_slice(&tid_len.to_be_bytes());
    req.extend_from_slice(tid_bytes);
    req.extend_from_slice(&0u64.to_be_bytes());
    stream.write_all(&req).await?;
    stream.flush().await?;

    receive_file_from_stream(stream, transfer_id, offer, received_files, outbound_tx).await
}

async fn handle_inbound_file_stream(
    mut stream: TcpStream,
    pending_files: Arc<Mutex<HashMap<String, PendingFileOffer>>>,
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    outbound_tx: mpsc::Sender<InnerFrame>,
) -> Result<(), NetError> {
    let _ = stream.set_nodelay(true);
    let (transfer_id, total, start) =
        read_header_with_timeout(&mut stream, FILE_HEADER_TIMEOUT).await?;
    let offer = {
        let mut guard = pending_files.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&transfer_id)
    }
    .ok_or_else(|| NetError::File("unknown transfer".into()))?;

    receive_file_after_header(
        stream,
        transfer_id,
        total,
        start,
        offer,
        received_files,
        outbound_tx,
    )
    .await
}

async fn receive_file_from_stream<S>(
    mut stream: S,
    transfer_id: String,
    offer: PendingFileOffer,
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    outbound_tx: mpsc::Sender<InnerFrame>,
) -> Result<(), NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (rx_tid, total, start) = read_header_with_timeout(&mut stream, FILE_HEADER_TIMEOUT).await?;
    if rx_tid != transfer_id {
        return Err(NetError::Handshake);
    }
    receive_file_after_header(
        stream,
        transfer_id,
        total,
        start,
        offer,
        received_files,
        outbound_tx,
    )
    .await
}

async fn receive_file_after_header<S>(
    mut stream: S,
    transfer_id: String,
    total: u64,
    start: u64,
    offer: PendingFileOffer,
    received_files: Arc<Mutex<VecDeque<ReceivedFile>>>,
    outbound_tx: mpsc::Sender<InnerFrame>,
) -> Result<(), NetError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    static PART_SEQ: AtomicU64 = AtomicU64::new(1);

    if start != 0 || total != offer.size || total > FILE_MAX {
        return Err(NetError::Handshake);
    }
    std::fs::create_dir_all(&offer.inbox_dir)?;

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
    let mut part_file = tokio::fs::File::create(&part_path).await?;

    let recv_res = async {
        let computed_digest = recv_chunks_to_sink(
            &mut stream,
            &mut part_file,
            &offer.token,
            &transfer_id,
            total,
            start,
            FILE_MAX,
            IncrementalSha256::new(),
            |_, _| Ok(()),
        )
        .await?;
        let expected_trailer = if offer.sha256_trailer {
            Some(recv_digest_trailer(&mut stream, &offer.token, &transfer_id).await?)
        } else {
            None
        };
        part_file.flush().await?;
        let _ = part_file.sync_data().await;
        Ok::<_, NetError>((computed_digest, expected_trailer))
    }
    .await;

    drop(part_file);

    let (digest, expected_trailer) = match recv_res {
        Ok(res) => res,
        Err(e) => {
            let _ = std::fs::remove_file(&part_path);
            return Err(e);
        }
    };

    let computed_hex = hex_lower(&digest);
    if let Some(expected_bytes) = expected_trailer {
        if digest != expected_bytes {
            let _ = std::fs::remove_file(&part_path);
            return Err(NetError::File("sha256 mismatch".into()));
        }
    } else if computed_hex != offer.expected_sha256 {
        let _ = std::fs::remove_file(&part_path);
        return Err(NetError::File("sha256 mismatch".into()));
    }

    let final_path = match reserve_unique_inbox_path(&offer.inbox_dir, &offer.file_name) {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&part_path);
            return Err(NetError::Io(e));
        }
    };
    if let Err(e) = std::fs::rename(&part_path, &final_path) {
        let _ = std::fs::remove_file(&part_path);
        let _ = std::fs::remove_file(&final_path);
        return Err(NetError::Io(e));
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
        let mut queue = received_files.lock().unwrap_or_else(|e| e.into_inner());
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
        if outbound_tx.try_send(done_frame).is_err() {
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

        // 1) Mismatched trailer must reject and leave inbox_dir empty.
        let received_files = Arc::new(Mutex::new(VecDeque::new()));
        let (outbound_tx, mut outbound_rx) = mpsc::channel(8);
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
        let offer_bad = PendingFileOffer {
            file_name: "bad.bin".into(),
            size: payload.len() as u64,
            expected_sha256: SHA256_TRAILER_PLACEHOLDER.to_string(),
            token,
            inbox_dir: inbox_dir.clone(),
            sha256_trailer: true,
            created_at: Instant::now(),
        };
        let err = receive_file_from_stream(
            reader,
            "tr_bad_trailer".into(),
            offer_bad,
            received_files.clone(),
            outbound_tx.clone(),
        )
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
        let offer_ok = PendingFileOffer {
            file_name: "good.bin".into(),
            size: payload.len() as u64,
            expected_sha256: SHA256_TRAILER_PLACEHOLDER.to_string(),
            token,
            inbox_dir: inbox_dir.clone(),
            sha256_trailer: true,
            created_at: Instant::now(),
        };
        receive_file_from_stream(
            reader_ok,
            "tr_ok_trailer".into(),
            offer_ok,
            received_files.clone(),
            outbound_tx,
        )
        .await
        .unwrap();
        sender_ok.await.unwrap();

        let rec = received_files.lock().unwrap().pop_front().unwrap();
        assert_eq!(rec.id, "tr_ok_trailer");
        assert_eq!(rec.name, "good.bin");
        assert_eq!(std::fs::read(&rec.path).unwrap(), payload);

        let frame = outbound_rx.try_recv().unwrap();
        assert_eq!(frame.ty, TYPE_FILE_DONE);
        let done = FileDone::from_payload(&frame.payload).unwrap();
        assert_eq!(done.transfer_id, "tr_ok_trailer");
        assert_eq!(done.sha256, hex_lower(&real_digest));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
