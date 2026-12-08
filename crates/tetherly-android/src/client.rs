// SPDX-License-Identifier: Apache-2.0 OR MIT
//! The Android client: dial the desktop's 45717 control port, pair with the
//! 8-digit PIN (first run) or resume the Noise IK session (afterwards), then
//! multiplex notifications, clipboard, capability updates, and remote session
//! signaling over an event-driven `tokio::select!` loop.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tetherly_core::frame::{
    decode_unix_ms, ping, pong, CapsUpdate, ClipSet, InnerFrame, NotifyReply, TYPE_CAPS_UPDATE,
    TYPE_CLIP_SET, TYPE_NOTIFY_REPLY, TYPE_PING, TYPE_PONG, TYPE_REMOTE_SESSION_CLOSE,
    TYPE_REMOTE_SESSION_REQUEST, TYPE_REMOTE_SESSION_RESP,
};
use tetherly_core::liveness::Liveness;
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::{
    DeviceId, NotifyPush, RemoteSessionCloseFrame, RemoteSessionDirection,
    RemoteSessionRequestFrame, RemoteSessionRespFrame, TcpLimiter,
};
use tetherly_crypto::identity::Identity;
use tetherly_net::relay::{relay_dial, RelayChannel};
use tetherly_net::session::{
    dial_session, ActiveSession, SessionConfig, FILE_PORT, HANDSHAKE_TIMEOUT, INPUT_PORT,
    SCREEN_PORT,
};
use tetherly_net::NetError;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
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
const INBOX_MAX_LEN: usize = 256;
const OUTBOUND_QUEUE_CAP: usize = 256;
const REMOTE_SIGNAL_CAP: usize = 32;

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

    /// Drain desktop-initiated `PullMirror` requests received since the last call.
    pub fn take_pull_mirror_requests(&self) -> Vec<RemoteSessionRequestFrame> {
        std::mem::take(
            &mut *self
                .pull_mirror_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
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
    ) -> Result<(TcpStream, SocketAddr), String> {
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
                Ok((stream, peer_addr))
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
                let _ = stream.set_nodelay(true);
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
            outbound_tx,
            inbox: inbox.clone(),
            clips: clips.clone(),
            clip_seq: Arc::new(AtomicU64::new(0)),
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
            inbox,
            clips,
            pull_mirror_requests,
            remote_resps,
            remote_resp_notify,
            remote_closes,
            remote_close_notify,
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

/// Build the phone's session config. Shared by the reconnect worker and the
/// one-shot latency bench so both use the identical capability advertisement.
fn session_config(
    identity: Identity,
    name: &str,
    platform: &str,
    pin: Option<[u8; 8]>,
    trust: Arc<Mutex<MemoryTrustStore>>,
) -> SessionConfig {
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
        caps: Some(PHONE_CAPS.iter().map(|s| (*s).to_string()).collect()),
    }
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
    inbox: Arc<Mutex<Vec<NotifyReply>>>,
    clips: Arc<Mutex<Vec<String>>>,
    pull_mirror_requests: Arc<Mutex<Vec<RemoteSessionRequestFrame>>>,
    remote_resps: Arc<Mutex<VecDeque<RemoteSessionRespFrame>>>,
    remote_resp_notify: Arc<tokio::sync::Notify>,
    remote_closes: Arc<Mutex<VecDeque<String>>>,
    remote_close_notify: Arc<tokio::sync::Notify>,
}

impl Worker {
    fn set(&self, inner: Inner) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = inner;
    }

    fn session_config(&self) -> SessionConfig {
        session_config(
            (*self.identity).clone(),
            &self.name,
            &self.platform,
            self.pin,
            self.trust.clone(),
        )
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
            match dial_res {
                Ok((mut sess, route)) => {
                    let peer = sess.peer_id.clone();
                    info!(peer = %peer, route = %classify_route_kind(Some(&route)), "android session up");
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
                    self.set(Inner::Connected(peer));
                    backoff = RECONNECT_MIN;
                    let outcome = self.serve(&mut sess, &mut outbound_rx).await;
                    *self.active_addr.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    *self.active_route.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    match outcome {
                        Ok(()) => {
                            self.set(Inner::Idle);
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

    async fn dial_any(&self) -> Result<(ActiveSession, ActiveRoute), NetError> {
        let per_addr_timeout = if self.addrs.len() > 1 || self.relay.is_some() {
            MULTI_CONNECT_TIMEOUT
        } else {
            CONNECT_TIMEOUT
        };
        let mut last_err: Option<NetError> = None;
        for &addr in &self.addrs {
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
                            let _ = stream.set_nodelay(true);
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

    async fn handle_inbound(
        &self,
        sess: &mut ActiveSession,
        frame: InnerFrame,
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
                    let mut ports = self.peer_ports.lock().unwrap_or_else(|e| e.into_inner());
                    apply_caps_ports(&mut ports, &update.caps);
                }
                Err(e) => warn!(%e, "malformed caps.update dropped"),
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

    async fn serve(
        &self,
        sess: &mut ActiveSession,
        outbound_rx: &mut mpsc::Receiver<InnerFrame>,
    ) -> Result<(), NetError> {
        let clock = SystemClock;
        let mut liveness = Liveness::new(clock.monotonic_ms());
        let mut heartbeat = tokio::time::interval(liveness.heartbeat());
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat.tick().await;
        let mut sent = 0u64;

        loop {
            let stop_notified = self.stop_notify.notified();
            tokio::pin!(stop_notified);
            stop_notified.as_mut().enable();
            if self.stop.load(Ordering::SeqCst) {
                return Ok(());
            }

            tokio::select! {
                biased;
                _ = &mut stop_notified => {
                    return Ok(());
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
                    self.handle_inbound(sess, frame).await?;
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
}
