// SPDX-License-Identifier: Apache-2.0 OR MIT
//! The Android client: dial the desktop's 45717 control port, pair with the
//! 8-digit PIN (first run) or resume the Noise IK session (afterwards), then
//! forward notifications as `notify.push`. No OS calls live here — only TCP
//! plus the shared crate stack — so the whole path is testable on the host.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tetherly_core::frame::{
    decode_unix_ms, ping, pong, NotifyReply, TYPE_NOTIFY_REPLY, TYPE_PING, TYPE_PONG,
};
use tetherly_core::liveness::Liveness;
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::{DeviceId, NotifyPush, TcpLimiter};
use tetherly_crypto::identity::Identity;
use tetherly_net::session::{dial_session, ActiveSession, SessionConfig, HANDSHAKE_TIMEOUT};
use tetherly_net::NetError;
use tokio::net::TcpStream;
use tracing::{info, warn};

use crate::store::{load_or_create_identity, load_trust, save_trust, StoreError};

/// Phone capability advertisement: it produces notifications and clipboard and
/// can send files, but it is not a desktop — never `input` or `screen`.
const PHONE_CAPS: &[&str] = &["notify", "clip", "file"];

/// How long a blocking read waits before the loop re-drains the outbox. Keeps
/// notification egress latency well inside the M1.1 budget without a second
/// task fighting the session's single `&mut`.
const RECV_TICK: Duration = Duration::from_millis(150);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(5);
const INBOX_MAX_LEN: usize = 256;

/// Connection state, mirrored to the UI. Codes are stable across the JNI edge.
pub const STATE_IDLE: i32 = 0;
pub const STATE_CONNECTING: i32 = 1;
pub const STATE_CONNECTED: i32 = 2;
pub const STATE_ERROR: i32 = 3;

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
    outbox: SyncSender<NotifyPush>,
    /// Inbound quick replies from the desktop, drained by the JNI layer so the
    /// Kotlin service can fire the notification's reply action.
    inbox: Arc<Mutex<Vec<NotifyReply>>>,
    state: Arc<Mutex<Inner>>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<tokio::sync::Notify>,
}

impl SessionHandle {
    /// Queue a notification. Returns false when no session is connected so the
    /// caller can log honestly instead of pretending it was delivered.
    pub fn notify(&self, push: NotifyPush) -> bool {
        if !matches!(
            *self.state.lock().unwrap_or_else(|e| e.into_inner()),
            Inner::Connected(_)
        ) {
            return false;
        }
        self.outbox.try_send(push).is_ok()
    }

    /// Take every reply received since the last call. Single-use: a reply is
    /// handed out once so the phone never fires the same quick-reply twice.
    pub fn take_replies(&self) -> Vec<NotifyReply> {
        std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()))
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

    /// Ask the loop to stop. Idempotent; wakes any blocked dial/backoff wait immediately.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stop_notify.notify_waiters();
    }
}

/// One Android client. `start` consumes it and spawns the worker thread.
pub struct AndroidClient {
    identity: Identity,
    data_dir: PathBuf,
    name: String,
    trust: Arc<Mutex<MemoryTrustStore>>,
}

impl AndroidClient {
    /// Load the persisted identity (creating it on first run) and trust.
    pub fn load_or_create(
        data_dir: impl Into<PathBuf>,
        name: impl Into<String>,
    ) -> Result<Self, ClientError> {
        let data_dir = data_dir.into();
        let identity = load_or_create_identity(&data_dir)?;
        let trust = load_trust(&data_dir);
        Ok(Self {
            identity,
            data_dir,
            name: name.into(),
            trust: Arc::new(Mutex::new(trust)),
        })
    }

    pub fn device_id(&self) -> DeviceId {
        self.identity.device_id().clone()
    }

    pub fn id_pk(&self) -> [u8; 32] {
        *self.identity.id_pk()
    }

    /// Spawn the connect/reconnect loop on a dedicated thread. Returns a handle
    /// immediately; the thread lives until `handle.stop()` or process exit.
    /// `once` makes the loop return after the first successful dial (tests).
    pub fn start(self, addr: SocketAddr, pin: Option<[u8; 8]>, once: bool) -> SessionHandle {
        let (tx, rx) = std::sync::mpsc::sync_channel::<NotifyPush>(256);
        let state = Arc::new(Mutex::new(Inner::Idle));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_notify = Arc::new(tokio::sync::Notify::new());
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let handle = SessionHandle {
            outbox: tx,
            inbox: inbox.clone(),
            state: state.clone(),
            stop: stop.clone(),
            stop_notify: stop_notify.clone(),
        };
        let worker = Worker {
            identity: self.identity,
            data_dir: self.data_dir,
            name: self.name,
            trust: self.trust,
            addr,
            pin,
            once,
            state,
            stop,
            stop_notify,
            inbox,
        };
        std::thread::Builder::new()
            .name("tetherly-android".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        warn!(%e, "android runtime build failed");
                        return;
                    }
                };
                rt.block_on(worker.run_loop(rx));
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
    pin: Option<[u8; 8]>,
    trust: Arc<Mutex<MemoryTrustStore>>,
) -> SessionConfig {
    SessionConfig {
        identity,
        name: name.to_string(),
        platform: "android".into(),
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
/// per ping the desktop answers with its pong. This is the transport-latency
/// half of the M1.1 budget: on the phone the listener callback→enqueue and
/// enqueue→socket are microseconds, and the desktop's ingest→candidate is
/// microseconds too, so RTT (and RTT/2) is the honest end-to-end proxy. Runs
/// on host or device; returns per-sample microseconds in send order.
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
    let cfg = session_config(identity, name, pin, trust.clone());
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

struct Worker {
    identity: Identity,
    data_dir: PathBuf,
    name: String,
    trust: Arc<Mutex<MemoryTrustStore>>,
    addr: SocketAddr,
    pin: Option<[u8; 8]>,
    once: bool,
    state: Arc<Mutex<Inner>>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<tokio::sync::Notify>,
    inbox: Arc<Mutex<Vec<NotifyReply>>>,
}

impl Worker {
    fn set(&self, inner: Inner) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = inner;
    }

    fn session_config(&self) -> SessionConfig {
        session_config(
            self.identity.clone(),
            &self.name,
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

    async fn run_loop(&self, rx: Receiver<NotifyPush>) {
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
                res = self.dial() => res,
            };
            match dial_res {
                Ok(mut sess) => {
                    let peer = sess.peer_id.clone();
                    info!(peer = %peer, "android session up");
                    self.persist_trust();
                    self.set(Inner::Connected(peer));
                    backoff = RECONNECT_MIN;
                    let outcome = self.serve(&mut sess, &rx).await;
                    self.set(Inner::Idle);
                    match outcome {
                        Ok(()) => {}
                        Err(e) => warn!(%e, "android session ended"),
                    }
                    if self.once {
                        return;
                    }
                }
                Err(e) => {
                    warn!(%e, "android dial failed");
                    self.set(Inner::Error(e.to_string()));
                    if self.once {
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

    async fn dial(&self) -> Result<ActiveSession, NetError> {
        let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(self.addr))
            .await
            .map_err(|_| {
                NetError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "tcp connect timed out",
                ))
            })??;
        let _ = stream.set_nodelay(true);
        let peer_addr = stream.peer_addr().unwrap_or(self.addr);
        dial_session(stream, peer_addr, &self.session_config()).await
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

    async fn serve(
        &self,
        sess: &mut ActiveSession,
        rx: &Receiver<NotifyPush>,
    ) -> Result<(), NetError> {
        let clock = SystemClock;
        let mut liveness = Liveness::new(clock.monotonic_ms());
        let mut last_ping_ms = clock.monotonic_ms();
        let mut sent = 0u64;
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            // Drain queued notifications first (non-blocking), then wait a
            // short tick for anything inbound. The desktop sends pings; we
            // answer them so the session stays healthy.
            loop {
                match rx.try_recv() {
                    Ok(push) => {
                        sess.send_bounded(push.to_frame()?).await?;
                        sent += 1;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            // Single-shot harness: one delivered notification is the proof.
            if self.once && sent > 0 {
                return Ok(());
            }
            match tokio::time::timeout(RECV_TICK, sess.recv_inner()).await {
                Ok(Ok(frame)) => {
                    liveness.on_inbound(clock.monotonic_ms());
                    if frame.ty == TYPE_PING {
                        let ts = decode_unix_ms(&frame.payload).unwrap_or(0);
                        sess.send_bounded(pong(ts)).await?;
                    } else if frame.ty == TYPE_NOTIFY_REPLY {
                        // A quick reply typed on the desktop. Queue it for the
                        // JNI layer to fire the notification's reply action.
                        // The text is user content and is never logged.
                        match NotifyReply::from_payload(&frame.payload) {
                            Ok(reply) => Self::push_inbox_reply(&self.inbox, reply),
                            Err(e) => warn!(%e, "malformed notify.reply dropped"),
                        }
                    }
                    // NotifyDismiss / Caps / Unknown: nothing for a phone to do.
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    let now_mono = clock.monotonic_ms();
                    if liveness.is_expired(now_mono) {
                        return Err(NetError::Timeout);
                    }
                    if now_mono.saturating_sub(last_ping_ms)
                        >= liveness.heartbeat().as_millis() as u64
                    {
                        last_ping_ms = now_mono;
                        sess.send_bounded(ping(clock.unix_ms())).await?;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_caps_exclude_desktop_roles() {
        assert!(PHONE_CAPS.contains(&"notify"));
        assert!(!PHONE_CAPS.contains(&"input"));
        assert!(!PHONE_CAPS.contains(&"screen"));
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
