// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::codec::{
    read_len_prefixed, write_len_prefixed, write_tagged, BufferedTcpReader, SessionRead,
    TaggedReader, MAX_OUTER, TAG_DATA, TAG_REKEY,
};
use crate::error::NetError;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tetherly_core::dedup::TcpLimiter;
use tetherly_core::frame::{
    decode_unix_ms, ping, pong, InnerFrame, IK_CONFIRM_CAP, TYPE_PING, TYPE_PONG,
};
use tetherly_core::hello::Hello;
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock, TrustStore};
use tetherly_core::replay::ReplayGuard;
use tetherly_core::session::{
    commit_trust, dispose_hello, HelloDisposition, LockoutTable, PIN_TTL,
};
use tetherly_core::{CoreError, DeviceId};
use tetherly_crypto::identity::Identity;
use tetherly_crypto::noise::{prologue, rekey_prologue, NoiseHandshake, NoiseTransport};
use tetherly_crypto::pairbind::{decrypt_pairbind, encrypt_pairbind, PairBind, PairBindRole};
use tetherly_crypto::spake::SpakeRole;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{debug, warn};
use zeroize::Zeroizing;

/// Process-global concurrency cap for Argon2id (64 MiB each) during pairing so
/// unauthenticated connection floods cannot allocate unbounded `64 MiB * N` RAM.
static ARGON2_SEMAPHORE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub const CONTROL_PORT: u16 = 45717;
pub const FILE_PORT: u16 = 45718;
pub const INPUT_PORT: u16 = 45719;
pub const SCREEN_PORT: u16 = 45720;

/// Handshake I/O budget. Argon2id itself is ~hundreds of ms; 20s covers a
/// slow LAN plus KDF without hanging forever on a half-open TCP.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// Budget for one inner-frame write. A peer that stops reading leaves
/// `write_all` parked on a full kernel buffer with no error and no EOF, so an
/// unbounded write would wedge the session task forever while the caller keeps
/// queueing frames into the void. 15s is far past any healthy LAN round trip.
pub const SESSION_WRITE_TIMEOUT: Duration = Duration::from_secs(15);

/// I/O stream accepted by the Noise session layer.
///
/// Implementations must split the stream without changing its byte sequence.
/// TCP should use `TcpStream::into_split`; encrypted transports may use Tokio's
/// asynchronous split implementation.
pub trait SessionIo: AsyncRead + AsyncWrite + Send + Unpin + Sized {
    /// Apply the low-latency socket policy when this stream is a direct TCP
    /// connection. Encrypted relay streams intentionally leave this as a
    /// no-op because their underlying socket is owned by the relay transport.
    fn configure_low_latency(&self) {}

    fn into_session_parts(self) -> (Box<dyn SessionRead>, Box<dyn AsyncWrite + Send + Unpin>);
}

impl SessionIo for TcpStream {
    fn configure_low_latency(&self) {
        configure_low_latency_tcp(self);
    }

    fn into_session_parts(self) -> (Box<dyn SessionRead>, Box<dyn AsyncWrite + Send + Unpin>) {
        let (reader, writer) = self.into_split();
        (Box::new(reader), Box::new(writer))
    }
}

/// Tune an input-channel TCP socket for minimal queueing latency:
/// enable `TCP_NODELAY`, cap kernel send/receive buffers to 32 KiB to avoid
/// multi-hundred-millisecond bufferbloat, and request DSCP EF (`0xB8`).
pub fn configure_low_latency_tcp(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let sock = socket2::SockRef::from(stream);
    let _ = sock.set_send_buffer_size(32 * 1024);
    let _ = sock.set_recv_buffer_size(32 * 1024);
    let _ = sock.set_tos_v4(0xB8);
    #[cfg(not(any(windows, target_os = "ios", target_os = "tvos", target_os = "watchos")))]
    {
        let _ = sock.set_tclass_v6(0xB8);
    }
}

pub struct ActiveSession {
    pub peer_id: DeviceId,
    pub peer_hello: Hello,
    pub peer_addr: SocketAddr,
    pub freshly_paired: bool,
    reader: BufferedTcpReader,
    writer: Box<dyn AsyncWrite + Send + Unpin>,
    tagged_reader: TaggedReader,
    transport: NoiseTransport,
    next_msg_id: u64,
    replay: ReplayGuard,
    /// Everything needed to rebuild a fresh IK handshake in band. `snow` 0.9
    /// `TransportState` has no `rekey()`, so the SSOT mandates a new IK
    /// handshake (same static keys) after 2^24 messages or 3600s.
    rekey: RekeyContext,
    /// In-flight rekey. `send_inner`/`recv_inner` run inside `select!`, which
    /// may cancel them at an await; a rekey therefore cannot be a single
    /// `await`-heavy function but must resume from where it stopped.
    rekey_state: Option<RekeyInFlight>,
    /// Frames the peer sent under the old transport while our rekey handshake
    /// was in flight. Drained by `recv_inner` before reading the wire again.
    pending: VecDeque<InnerFrame>,
    /// Total encoded frame bytes currently buffered in `pending`.
    pending_bytes: usize,
    /// Encoded wire bytes committed for sending but not yet accepted by the
    /// socket. Once a frame is encrypted its nonce is spent, so it must reach
    /// the wire whole even if the future writing it is cancelled; every send
    /// and receive drains this first. Same idea as [`TaggedReader`] on the
    /// read side.
    outbox: Vec<u8>,
    outbox_sent: usize,
}

/// Keep the outbox allocation across frames, but do not pin a burst-sized
/// buffer for the rest of the session.
const OUTBOX_RETAIN: usize = 512 * 1024;

/// Maximum number of old-transport frames buffered while awaiting a rekey reply.
/// Sized to tolerate high-rate (e.g. 60fps screen + FEC + audio) bursts across
/// at least one RTT while waiting for the peer's `TAG_REKEY` response.
const MAX_REKEY_PENDING_FRAMES: usize = 4096;

/// Maximum total bytes of old-transport frames buffered while awaiting a rekey reply.
const MAX_REKEY_PENDING_BYTES: usize = 32 * 1024 * 1024;

fn pending_frame_bytes(frame: &InnerFrame) -> usize {
    std::mem::size_of::<u8>() + std::mem::size_of::<u64>() + frame.payload.len()
}

/// Static material for an in-band rekey. `Identity` and `Hello` are cheap to
/// clone and the values are fixed for the whole session.
struct RekeyContext {
    identity: Identity,
    local_hello: Hello,
    remote_hello: Hello,
    remote_n_pk: [u8; 32],
    /// Only the Noise initiator drives a rekey, so the two sides can never
    /// start one simultaneously. The responder reacts to the initiator's
    /// handshake message.
    we_initiate_noise: bool,
}

/// A rekey handshake resumable across cancellations. The `NoiseHandshake`
/// keeps its own ratchet state; we only track which step comes next so a
/// `select!`-cancelled send/recv can re-enter without re-ratcheting.
///
/// Only the initiator ever has one: its `m1` is committed to the outbox when
/// the handshake starts, so the remaining step is always "await `m2`". The
/// responder commits `m2` and swaps transports in one synchronous step.
struct RekeyInFlight {
    hs: NoiseHandshake,
    started: tokio::time::Instant,
}

impl ActiveSession {
    /// A rekey is due when the live transport hit its counter/time limit, or
    /// when a rekey was already started and cancelled before finishing (the
    /// responder's old transport may itself not be "due", so the in-flight
    /// state has to force the resume).
    fn rekey_due(&self, now_unix: u64) -> bool {
        self.rekey_state.is_some() || self.transport.needs_rekey(now_unix)
    }

    pub async fn send_inner(&mut self, mut frame: InnerFrame) -> Result<(), NetError> {
        if !self.outbox.is_empty() {
            self.flush_outbox_bounded().await?;
        }
        if self.rekey_due(unix_now()) {
            self.drive_rekey().await?;
        }
        frame.msg_id = self.next_msg_id();
        let plain = frame.encode()?;
        // A fresh transport never needs a rekey, so this does not re-enter.
        let ct = self.transport.encrypt(&plain)?;
        self.queue_tagged(TAG_DATA, &ct)?;
        self.flush_outbox_bounded().await
    }

    /// Commit `tag | u32 len | body` to the outbox. Synchronous, so a frame is
    /// either fully committed or not at all.
    fn queue_tagged(&mut self, tag: u8, body: &[u8]) -> Result<(), NetError> {
        if body.len() > MAX_OUTER {
            return Err(NetError::TooLarge);
        }
        self.outbox.reserve(5 + body.len());
        self.outbox.push(tag);
        self.outbox
            .extend_from_slice(&(body.len() as u32).to_be_bytes());
        self.outbox.extend_from_slice(body);
        Ok(())
    }

    /// Push committed bytes to the socket. Cancellation-safe: `write` either
    /// accepted `n` bytes (recorded before the next await) or none. Keep the
    /// committed bytes until `flush` completes: if that await is cancelled,
    /// the next attempt retries the flush without writing the frame twice.
    async fn flush_outbox(&mut self) -> Result<(), NetError> {
        while self.outbox_sent < self.outbox.len() {
            let n = self.writer.write(&self.outbox[self.outbox_sent..]).await?;
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into());
            }
            self.outbox_sent += n;
        }
        if !self.outbox.is_empty() {
            self.writer.flush().await?;
            self.outbox.clear();
            self.outbox_sent = 0;
            if self.outbox.capacity() > OUTBOX_RETAIN {
                self.outbox.shrink_to(OUTBOX_RETAIN);
            }
        }
        Ok(())
    }

    /// Bound every outbox write, including flushes triggered by receive and
    /// rekey paths. A timeout drops only this future; `flush_outbox` retains
    /// its progress so a later call can resume without duplicating bytes.
    async fn flush_outbox_bounded(&mut self) -> Result<(), NetError> {
        match tokio::time::timeout(SESSION_WRITE_TIMEOUT, self.flush_outbox()).await {
            Ok(result) => result,
            Err(_) => Err(NetError::WriteStalled),
        }
    }

    /// [`send_inner`] under [`SESSION_WRITE_TIMEOUT`]. Bounding the write turns
    /// a silently wedged peer into a hard [`NetError::WriteStalled`] so the
    /// caller tears the session down instead of buffering into a black hole.
    /// On timeout the committed bytes stay in the outbox (the stream is never
    /// left mid-frame), but a peer that stalled for 15s is treated as dead —
    /// every caller tears the session down on this error.
    pub async fn send_bounded(&mut self, frame: InnerFrame) -> Result<(), NetError> {
        match tokio::time::timeout(SESSION_WRITE_TIMEOUT, self.send_inner(frame)).await {
            Ok(res) => res,
            Err(_) => Err(NetError::WriteStalled),
        }
    }

    pub async fn recv_inner(&mut self) -> Result<InnerFrame, NetError> {
        // Bytes a cancelled send (or a rekey `m2`) committed must reach the
        // peer even if this side only ever receives from now on.
        if !self.outbox.is_empty() {
            self.flush_outbox_bounded().await?;
        }
        // Frames the peer sent under the old transport while a rekey was
        // buffered by `send_inner` are already decrypted and ordered; deliver
        // them first.
        if let Some(frame) = self.pop_pending() {
            if !self.replay.check_and_record(frame.msg_id) {
                return Err(NetError::Replay);
            }
            return Ok(frame);
        }
        // Decouple `recv_inner` from blocking on `m2`: if we are the Noise
        // initiator and a rekey is due, commit + flush `m1` into `rekey_state`
        // now, then keep delivering old-transport `TAG_DATA` frames directly
        // until `TAG_REKEY` (`m2`) arrives from the responder.
        if self.rekey.we_initiate_noise && self.rekey_due(unix_now()) {
            self.start_rekey_initiator().await?;
        }
        let frame = loop {
            let (tag, body) = if let Some(inflight) = self.rekey_state.as_ref() {
                let remaining = HANDSHAKE_TIMEOUT.saturating_sub(inflight.started.elapsed());
                if remaining.is_zero() {
                    return Err(NetError::Timeout);
                }
                match tokio::time::timeout(
                    remaining,
                    self.tagged_reader.read_tagged(&mut self.reader),
                )
                .await
                {
                    Ok(res) => res?,
                    Err(_) => return Err(NetError::Timeout),
                }
            } else {
                self.tagged_reader.read_tagged(&mut self.reader).await?
            };
            match tag {
                TAG_DATA => {
                    let plain = self.transport.decrypt(&body)?;
                    break InnerFrame::decode(&plain)?;
                }
                TAG_REKEY => {
                    if let Some(inflight) = self.rekey_state.take() {
                        self.complete_rekey_initiator(inflight, &body)?;
                    } else if !self.rekey.we_initiate_noise {
                        // Only the initiator starts a rekey, so an inbound
                        // handshake message reaches us exclusively as `m1`.
                        self.accept_rekey_start(body).await?;
                    } else {
                        return Err(NetError::Handshake);
                    }
                    // New transport is active; loop to read the next frame.
                }
                _ => return Err(NetError::Handshake),
            }
        };
        if !self.replay.check_and_record(frame.msg_id) {
            return Err(NetError::Replay);
        }
        Ok(frame)
    }

    /// Non-blockingly receive the next already-available inner data frame without
    /// waiting on the socket. Used on the input receiver hot path to coalesce
    /// backlogged `Move` frames down to the latest pointer position.
    ///
    /// Leaves EOF, partial frames, pending outbox flushes, and in-band rekeys
    /// for the async [`Self::recv_inner`] loop.
    pub fn try_recv_inner(&mut self) -> Result<Option<InnerFrame>, NetError> {
        if !self.outbox.is_empty() || self.rekey_due(unix_now()) {
            return Ok(None);
        }
        let frame = if let Some(frame) = self.pop_pending() {
            frame
        } else {
            let Some(body) = self.tagged_reader.try_read_tagged_data(&mut self.reader)? else {
                return Ok(None);
            };
            let plain = self.transport.decrypt(&body)?;
            InnerFrame::decode(&plain)?
        };
        if !self.replay.check_and_record(frame.msg_id) {
            return Err(NetError::Replay);
        }
        Ok(Some(frame))
    }

    /// Compute the prologue for an in-band `TAG_REKEY` handshake. When both
    /// peers advertise [`IK_CONFIRM_CAP`], bind the rekey prologue to the active
    /// transport's handshake hash so an initial or prior `m1` cannot be replayed
    /// as a `TAG_REKEY`.
    fn current_rekey_prologue(&self) -> Result<[u8; 32], NetError> {
        let base = prologue(&self.rekey.local_hello, &self.rekey.remote_hello)?;
        if supports_ik_confirm(&self.rekey.local_hello, &self.rekey.remote_hello) {
            Ok(rekey_prologue(&base, self.transport.handshake_hash()))
        } else {
            Ok(base)
        }
    }

    /// Initiator: start an in-band rekey if one isn't already in flight and
    /// flush `m1` onto the wire. Cancellation-safe (`m1` stays in `outbox` and
    /// handshake state stays in `rekey_state`).
    async fn start_rekey_initiator(&mut self) -> Result<(), NetError> {
        if self.rekey_state.is_none() {
            let p = self.current_rekey_prologue()?;
            let mut hs =
                NoiseHandshake::initiator(&self.rekey.identity, &self.rekey.remote_n_pk, &p)?;
            let m1 = hs.write_message(b"")?;
            self.queue_tagged(TAG_REKEY, &m1)?;
            self.rekey_state = Some(RekeyInFlight {
                hs,
                started: tokio::time::Instant::now(),
            });
        }
        self.flush_outbox_bounded().await
    }

    fn complete_rekey_initiator(
        &mut self,
        mut inflight: RekeyInFlight,
        body: &[u8],
    ) -> Result<(), NetError> {
        inflight.hs.read_message(body)?;
        if !inflight.hs.is_handshake_finished() {
            return Err(NetError::Handshake);
        }
        let mut transport = inflight.hs.into_transport()?;
        transport.set_started(unix_now());
        self.transport = transport;
        debug!(peer = %self.peer_id, "noise rekey complete (initiator)");
        Ok(())
    }

    /// Advance an in-band rekey if the transport is due, and run it to
    /// completion. Cancellation-safe: `m1` is committed to the outbox and the
    /// handshake parked in `self.rekey_state` before any await.
    async fn drive_rekey(&mut self) -> Result<(), NetError> {
        if self.rekey_state.is_none() && !self.rekey.we_initiate_noise {
            // The responder never starts a rekey; it waits for the
            // initiator's `m1`. Reusing a spent transport for one more
            // frame is harmless — only the initiator's counter gates the
            // boundary.
            return Ok(());
        }
        // `m1` must be on the wire before waiting for the reply.
        self.start_rekey_initiator().await?;
        let remaining = self
            .rekey_state
            .as_ref()
            .map(|s| HANDSHAKE_TIMEOUT.saturating_sub(s.started.elapsed()))
            .unwrap_or(HANDSHAKE_TIMEOUT);
        if remaining.is_zero() {
            return Err(NetError::Timeout);
        }
        match tokio::time::timeout(remaining, self.await_rekey_reply()).await {
            Ok(res) => res,
            Err(_) => Err(NetError::Timeout),
        }
    }

    /// Initiator: wait for `m2` and swap transports. The handshake stays in
    /// `self.rekey_state` across every await, so a `select!`-cancelled call
    /// resumes the same handshake instead of dropping or re-ratcheting it.
    async fn await_rekey_reply(&mut self) -> Result<(), NetError> {
        loop {
            let (tag, body) = self.tagged_reader.read_tagged(&mut self.reader).await?;
            match tag {
                TAG_REKEY => {
                    let inflight = self.rekey_state.take().expect("rekey in flight");
                    return self.complete_rekey_initiator(inflight, &body);
                }
                TAG_DATA => {
                    // Old-transport frame racing ahead of the peer's `m2`:
                    // decrypt under the old transport, deliver after the swap.
                    let plain = self.transport.decrypt(&body)?;
                    self.push_pending(InnerFrame::decode(&plain)?)?;
                }
                _ => return Err(NetError::Handshake),
            }
        }
    }

    /// The peer started a rekey: read `m1`, verify its static, build `m2`, then
    /// hand off to `rekey_step` to write it. The static check is the same as
    /// the initial handshake — a replayed `Hello` must not let an attacker
    /// substitute their own static key mid-session.
    async fn accept_rekey_start(&mut self, m1: Vec<u8>) -> Result<(), NetError> {
        let p = self.current_rekey_prologue()?;
        let mut hs = NoiseHandshake::responder(&self.rekey.identity, &p)?;
        hs.read_message(&m1)?;
        match hs.remote_static() {
            Some(k) if k == self.rekey.remote_n_pk.as_slice() => {}
            _ => return Err(NetError::StaticKeyChanged),
        }
        let m2 = hs.write_message(b"")?;
        // In IK the responder's handshake only completes once `m2` is written.
        if !hs.is_handshake_finished() {
            return Err(NetError::Handshake);
        }
        // Commit `m2` and swap in one synchronous step: every frame queued
        // after it is encrypted under the new transport, and a cancelled
        // flush finishes on the next send/recv.
        self.queue_tagged(TAG_REKEY, &m2)?;
        let mut transport = hs.into_transport()?;
        transport.set_started(unix_now());
        self.transport = transport;
        debug!(peer = %self.peer_id, "noise rekey complete (responder)");
        self.flush_outbox_bounded().await
    }

    pub fn handshake_hash(&self) -> &[u8; 32] {
        self.transport.handshake_hash()
    }

    /// Test-only: force the transport to be "due for rekey" so the in-band
    /// rekey can be exercised without sending 2^24 frames. Production must
    /// never call this.
    #[doc(hidden)]
    pub fn debug_force_rekey_due(&mut self) {
        self.transport.debug_force_rekey_due();
    }

    fn push_pending(&mut self, frame: InnerFrame) -> Result<(), NetError> {
        let bytes = pending_frame_bytes(&frame);
        if self.pending.len() >= MAX_REKEY_PENDING_FRAMES
            || self.pending_bytes.saturating_add(bytes) > MAX_REKEY_PENDING_BYTES
        {
            return Err(NetError::Handshake);
        }
        self.pending_bytes = self.pending_bytes.saturating_add(bytes);
        self.pending.push_back(frame);
        Ok(())
    }

    fn pop_pending(&mut self) -> Option<InnerFrame> {
        let frame = self.pending.pop_front()?;
        self.pending_bytes = self
            .pending_bytes
            .saturating_sub(pending_frame_bytes(&frame));
        Some(frame)
    }

    pub fn peer_is_desktop(&self) -> bool {
        tetherly_core::is_desktop_platform(&self.peer_hello.platform)
    }

    pub async fn recv_event(&mut self) -> Result<crate::dispatch::SessionEvent, NetError> {
        crate::dispatch::SessionEvent::from_frame(self.recv_inner().await?)
    }

    pub async fn ping_pong(&mut self, unix_ms: u64) -> Result<u64, NetError> {
        self.send_inner(ping(unix_ms)).await?;
        let reply = self.recv_inner().await?;
        if reply.ty != TYPE_PONG {
            return Err(NetError::Handshake);
        }
        decode_unix_ms(&reply.payload).ok_or(NetError::Handshake)
    }

    fn next_msg_id(&mut self) -> u64 {
        let id = self.next_msg_id;
        self.next_msg_id = self.next_msg_id.saturating_add(1);
        id
    }
}

pub struct SessionConfig {
    pub identity: Identity,
    pub name: String,
    pub platform: String,
    pub trust: Arc<Mutex<MemoryTrustStore>>,
    pub lockout: Arc<Mutex<LockoutTable>>,
    pub tcp_limiter: Arc<Mutex<TcpLimiter>>,
    pub pin: Option<[u8; 8]>,
    pub pin_created_ms: u64,
    pub clock: Arc<dyn Clock>,
    pub handshake_timeout: Duration,
    /// Test-only MITM fixture. Production callers leave this `None`.
    pub hello_override: Option<Hello>,
    /// Input port 45719: Noise IK resume only. Pairing stays on 45717.
    pub resume_only: bool,
    /// Screen port 45720: Noise IK resume only. Pairing stays on 45717.
    pub screen_only: bool,
    /// Explicit Hello capability list. `None` derives from the port flags, so
    /// a plain caller advertises the full desktop set. The Android client sets
    /// `Some(["notify","clip","file"])` — a phone is not a desktop and must not
    /// claim input or screen.
    pub caps: Option<Vec<String>>,
    /// True when this session arrived over a blind relay (synthetic peer IP
    /// such as `127.254.0.1`). Relayed sessions isolate lockout to `by_peer` +
    /// the global PIN fail cap (passing `None` for IP) and do not collide with
    /// LAN per-IP `TcpLimiter` buckets.
    pub is_relayed: bool,
}

impl Clone for SessionConfig {
    fn clone(&self) -> Self {
        Self {
            identity: self.identity.clone(),
            name: self.name.clone(),
            platform: self.platform.clone(),
            trust: self.trust.clone(),
            lockout: self.lockout.clone(),
            tcp_limiter: self.tcp_limiter.clone(),
            pin: self.pin,
            pin_created_ms: self.pin_created_ms,
            clock: self.clock.clone(),
            handshake_timeout: self.handshake_timeout,
            hello_override: self.hello_override.clone(),
            resume_only: self.resume_only,
            screen_only: self.screen_only,
            caps: self.caps.clone(),
            is_relayed: self.is_relayed,
        }
    }
}

impl SessionConfig {
    fn hello(&self) -> Hello {
        self.hello_override.clone().unwrap_or_else(|| {
            let caps: Vec<&str> = if let Some(explicit) = &self.caps {
                explicit.iter().map(String::as_str).collect()
            } else if self.screen_only {
                // The screen channel is also resume_only; screen_only is the
                // more specific one, so it wins the advertised cap.
                vec!["screen", IK_CONFIRM_CAP]
            } else if self.resume_only {
                vec!["input", IK_CONFIRM_CAP]
            } else {
                vec!["notify", "clip", "file", "input", "screen", IK_CONFIRM_CAP]
            };
            self.identity.hello(&self.name, &self.platform, &caps)
        })
    }

    fn now_ms(&self) -> u64 {
        self.clock.unix_ms()
    }
}

fn unix_now() -> u64 {
    SystemClock.unix_ms() / 1000
}

fn pair_role(we_initiate_noise: bool) -> PairBindRole {
    if we_initiate_noise {
        PairBindRole::Initiator
    } else {
        PairBindRole::Responder
    }
}

fn supports_ik_confirm(local_hello: &Hello, remote_hello: &Hello) -> bool {
    local_hello.caps.iter().any(|c| c == IK_CONFIRM_CAP)
        && remote_hello.caps.iter().any(|c| c == IK_CONFIRM_CAP)
}

pub async fn accept_session<S: SessionIo>(
    stream: S,
    peer_addr: SocketAddr,
    cfg: &SessionConfig,
) -> Result<ActiveSession, NetError> {
    if !cfg.is_relayed {
        let mut lim = cfg.tcp_limiter.lock().expect("tcp limiter");
        if !lim.allow(peer_addr.ip(), cfg.now_ms()) {
            return Err(NetError::RateLimited);
        }
    }
    handshake(stream, peer_addr, cfg, false).await
}

pub async fn dial_session<S: SessionIo>(
    stream: S,
    peer_addr: SocketAddr,
    cfg: &SessionConfig,
) -> Result<ActiveSession, NetError> {
    handshake(stream, peer_addr, cfg, true).await
}

async fn with_deadline<T, F>(deadline: tokio::time::Instant, fut: F) -> Result<T, NetError>
where
    F: std::future::Future<Output = Result<T, NetError>>,
{
    match tokio::time::timeout_at(deadline, fut).await {
        Ok(r) => r,
        Err(_) => Err(NetError::Timeout),
    }
}

async fn write_then_read(
    reader: &mut BufferedTcpReader,
    writer: &mut Box<dyn AsyncWrite + Send + Unpin>,
    outbound: &[u8],
    initiator: bool,
) -> Result<Vec<u8>, NetError> {
    if initiator {
        write_len_prefixed(writer, outbound).await?;
        read_len_prefixed(reader).await
    } else {
        let inbound = read_len_prefixed(reader).await?;
        write_len_prefixed(writer, outbound).await?;
        Ok(inbound)
    }
}

async fn handshake<S: SessionIo>(
    stream: S,
    peer_addr: SocketAddr,
    cfg: &SessionConfig,
    we_initiate_noise: bool,
) -> Result<ActiveSession, NetError> {
    let deadline = tokio::time::Instant::now() + cfg.handshake_timeout;
    let (reader, writer) = stream.into_session_parts();
    let mut reader = BufferedTcpReader::with_capacity(8192, reader);
    let mut writer = writer;
    let local_hello = cfg.hello();
    let local_hello_bytes = local_hello.to_canonical_bytes()?;
    let remote_bytes = with_deadline(
        deadline,
        write_then_read(
            &mut reader,
            &mut writer,
            &local_hello_bytes,
            we_initiate_noise,
        ),
    )
    .await?;
    let remote_hello = match Hello::from_bytes(&remote_bytes) {
        Ok(h) => h,
        Err(CoreError::DeviceIdMismatch) => return Err(NetError::DeviceIdMismatch),
        Err(e) => return Err(e.into()),
    };

    let disposition = {
        let store = cfg.trust.lock().expect("trust");
        match dispose_hello(&remote_hello, &*store) {
            Ok(d) => d,
            Err(CoreError::StaticKeyChanged) => return Err(NetError::StaticKeyChanged),
            Err(e) => return Err(e.into()),
        }
    };

    match disposition {
        HelloDisposition::Pair => {
            // screen_only is also resume_only; report the more specific one.
            if cfg.screen_only {
                return Err(NetError::ScreenRequiresTrust);
            }
            if cfg.resume_only {
                return Err(NetError::InputRequiresTrust);
            }
            // In unoptimized debug builds (such as parallel `cargo test --workspace`),
            // Argon2id (64 MiB, t=3) is ~30-50x slower than release, so 30+ parallel
            // pairing tests serialized by the 2-permit `ARGON2_SEMAPHORE` need more
            // than 20s to drain. Release builds enforce the exact `deadline`, and
            // tests setting a shorter custom timeout keep it unchanged.
            let pair_deadline = {
                #[cfg(debug_assertions)]
                {
                    if cfg.handshake_timeout >= HANDSHAKE_TIMEOUT {
                        tokio::time::Instant::now()
                            + cfg.handshake_timeout.max(Duration::from_secs(180))
                    } else {
                        deadline
                    }
                }
                #[cfg(not(debug_assertions))]
                {
                    deadline
                }
            };
            with_deadline(
                pair_deadline,
                pair_then_noise(
                    reader,
                    writer,
                    peer_addr,
                    cfg,
                    local_hello,
                    remote_hello,
                    we_initiate_noise,
                ),
            )
            .await
        }
        HelloDisposition::ResumeNoise => {
            with_deadline(
                deadline,
                finish_noise(
                    reader,
                    writer,
                    peer_addr,
                    cfg,
                    local_hello,
                    remote_hello,
                    we_initiate_noise,
                ),
            )
            .await
        }
    }
}

async fn pair_then_noise(
    mut reader: BufferedTcpReader,
    mut writer: Box<dyn AsyncWrite + Send + Unpin>,
    peer_addr: SocketAddr,
    cfg: &SessionConfig,
    local_hello: Hello,
    remote_hello: Hello,
    we_initiate_noise: bool,
) -> Result<ActiveSession, NetError> {
    let now_ms = cfg.now_ms();
    let lock_ip = (!cfg.is_relayed).then_some(peer_addr.ip());
    {
        let table = cfg.lockout.lock().expect("lock");
        if table.check(Some(&remote_hello.device_id), lock_ip, now_ms) {
            return Err(NetError::LockedOut);
        }
    }
    if now_ms.saturating_sub(cfg.pin_created_ms) > PIN_TTL.as_millis() as u64 {
        return Err(NetError::from(tetherly_crypto::CryptoError::PinExpired));
    }
    let pin = Zeroizing::new(cfg.pin.ok_or(NetError::WrongPin)?);
    let pin_ascii = Zeroizing::new(tetherly_core::pin::pin_ascii(&pin));
    drop(pin);

    let local_id_pk = *cfg.identity.id_pk();
    let remote_keys = remote_hello.decode_keys()?;

    let (id_lo, id_hi) = if cfg.identity.device_id().as_str() <= remote_hello.device_id.as_str() {
        (
            cfg.identity.device_id().as_str().as_bytes().to_vec(),
            remote_hello.device_id.as_str().as_bytes().to_vec(),
        )
    } else {
        (
            remote_hello.device_id.as_str().as_bytes().to_vec(),
            cfg.identity.device_id().as_str().as_bytes().to_vec(),
        )
    };
    let we_are_alice = cfg.identity.device_id().as_str() <= remote_hello.device_id.as_str();

    // Argon2id (64 MiB, t=3) is intentionally expensive; run it off the async
    // executor and bound concurrency globally so floods cannot OOM the host.
    let id_pk_left = local_id_pk;
    let id_pk_right = remote_keys.id_pk;
    let argon2_permit = ARGON2_SEMAPHORE
        .acquire()
        .await
        .map_err(|_| NetError::PairingFailed)?;
    let password = Zeroizing::new(
        tokio::task::spawn_blocking(move || {
            let _permit = argon2_permit;
            let p = pin_ascii;
            tetherly_crypto::derive_pair_password(&*p, &id_pk_left, &id_pk_right)
        })
        .await
        .map_err(|_| NetError::PairingFailed)??,
    );

    let spake = SpakeRole::start_with_password(we_are_alice, *password, &id_lo, &id_hi);
    drop(password);
    let inbound = write_then_read(
        &mut reader,
        &mut writer,
        spake.outbound_message(),
        we_initiate_noise,
    )
    .await?;
    let pair_key = Zeroizing::new(match spake.finish(&inbound) {
        Ok(k) => k,
        Err(_) => {
            fail_lock(cfg, &remote_hello.device_id, peer_addr);
            return Err(NetError::PairingFailed);
        }
    });

    let role = pair_role(we_initiate_noise);
    let bind = PairBind::sign(&cfg.identity);
    let ct = encrypt_pairbind(&*pair_key, &bind, role)?;
    let peer_ct = write_then_read(&mut reader, &mut writer, &ct, we_initiate_noise).await?;
    let peer_bind = match decrypt_pairbind(&*pair_key, &peer_ct, role.peer()) {
        Ok(b) => b,
        Err(_) => {
            fail_lock(cfg, &remote_hello.device_id, peer_addr);
            return Err(NetError::PairingFailed);
        }
    };
    drop(pair_key);

    if peer_bind.device_id != remote_hello.device_id
        || peer_bind.id_pk != remote_keys.id_pk
        || peer_bind.n_pk != remote_keys.n_pk
    {
        fail_lock(cfg, &remote_hello.device_id, peer_addr);
        return Err(NetError::PairingFailed);
    }

    // Noise must succeed before trust is durable. Leave alias empty on new pairing
    // so UI surfaces fall back to the peer's live/discovered hostname rather than
    // storing the raw device_id as a fake alias.
    let alias = String::new();
    let session = finish_noise(
        reader,
        writer,
        peer_addr,
        cfg,
        local_hello,
        remote_hello.clone(),
        we_initiate_noise,
    )
    .await;
    match session {
        Ok(mut s) => {
            {
                let mut store = cfg.trust.lock().expect("trust");
                commit_trust(&mut *store, &remote_hello, cfg.now_ms(), alias)?;
            }
            {
                let mut table = cfg.lockout.lock().expect("lock");
                table.success(Some(&remote_hello.device_id), lock_ip);
            }
            s.freshly_paired = true;
            debug!(peer = %remote_hello.device_id, "paired");
            Ok(s)
        }
        Err(e) => {
            // Do not remove from `cfg.trust` here: `commit_trust` only runs in
            // the `Ok` arm above, so removing on `Err` could erase a
            // pre-existing trusted peer if a stale PIN raced a socket drop.
            Err(e)
        }
    }
}

fn fail_lock(cfg: &SessionConfig, peer: &DeviceId, addr: SocketAddr) {
    let lock_ip = (!cfg.is_relayed).then_some(addr.ip());
    let mut table = cfg.lockout.lock().expect("lock");
    table.fail(Some(peer), lock_ip, cfg.now_ms());
    warn!(fails = table.fails_for(peer), "pairing failure recorded");
}

async fn finish_noise(
    mut reader: BufferedTcpReader,
    mut writer: Box<dyn AsyncWrite + Send + Unpin>,
    peer_addr: SocketAddr,
    cfg: &SessionConfig,
    local_hello: Hello,
    remote_hello: Hello,
    we_initiate_noise: bool,
) -> Result<ActiveSession, NetError> {
    let remote_n_pk = {
        let store = cfg.trust.lock().expect("trust");
        match store.get(&remote_hello.device_id) {
            Some(peer) => peer.n_pk,
            None => remote_hello.decode_keys()?.n_pk,
        }
    };
    let p = prologue(&local_hello, &remote_hello)?;
    let mut transport = if we_initiate_noise {
        let mut hs = NoiseHandshake::initiator(&cfg.identity, &remote_n_pk, &p)?;
        let m1 = hs.write_message(b"")?;
        write_len_prefixed(&mut writer, &m1).await?;
        let m2 = read_len_prefixed(&mut reader).await?;
        hs.read_message(&m2)?;
        if !hs.is_handshake_finished() {
            return Err(NetError::Handshake);
        }
        hs.into_transport()?
    } else {
        let mut hs = NoiseHandshake::responder(&cfg.identity, &p)?;
        let m1 = read_len_prefixed(&mut reader).await?;
        hs.read_message(&m1)?;
        // In IK the responder learns the initiator's static from message 1.
        // `remote_n_pk` is the key we trust for this device id (from the store
        // on the resume path, or the authenticated PairBind on the pair path);
        // if the initiator's actual static does not match, the peer merely
        // replayed a trusted Hello and must be refused.
        match hs.remote_static() {
            Some(k) if k == remote_n_pk.as_slice() => {}
            _ => return Err(NetError::StaticKeyChanged),
        }
        let m2 = hs.write_message(b"")?;
        write_len_prefixed(&mut writer, &m2).await?;
        if !hs.is_handshake_finished() {
            return Err(NetError::Handshake);
        }
        hs.into_transport()?
    };
    transport.set_started(unix_now());

    // Noise IK responder key confirmation: without a 3rd flight, an attacker
    // who replays a previously recorded `Hello_A || m1` passes responder IK
    // processing (before transport encryption) and would evict A's session.
    // When both peers advertise `ikconfirm=1`, the initiator proves possession
    // of the fresh transport key by sending an AEAD-encrypted empty frame
    // immediately after entering transport mode.
    let mut tagged_reader = TaggedReader::new();
    if supports_ik_confirm(&local_hello, &remote_hello) {
        if we_initiate_noise {
            let ct = transport.encrypt(b"")?;
            write_tagged(&mut writer, TAG_DATA, &ct).await?;
        } else {
            let (tag, body) = tagged_reader.read_tagged(&mut reader).await?;
            if tag != TAG_DATA {
                return Err(NetError::Handshake);
            }
            let pt = transport.decrypt(&body)?;
            if !pt.is_empty() {
                return Err(NetError::Handshake);
            }
        }
    }

    Ok(ActiveSession {
        peer_id: remote_hello.device_id.clone(),
        peer_hello: remote_hello.clone(),
        peer_addr,
        freshly_paired: false,
        reader,
        writer,
        tagged_reader,
        transport,
        next_msg_id: 1,
        replay: ReplayGuard::default(),
        rekey: RekeyContext {
            identity: cfg.identity.clone(),
            local_hello,
            remote_hello,
            remote_n_pk,
            we_initiate_noise,
        },
        rekey_state: None,
        pending: VecDeque::new(),
        pending_bytes: 0,
        outbox: Vec::new(),
        outbox_sent: 0,
    })
}

pub async fn serve_pong_once(session: &mut ActiveSession) -> Result<(), NetError> {
    let frame = session.recv_inner().await?;
    if frame.ty == TYPE_PING {
        let ts = decode_unix_ms(&frame.payload).unwrap_or(0);
        session.send_inner(pong(ts)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::write_tagged;
    use tokio::net::TcpListener;

    fn test_cfg(seed: u8, name: &str) -> SessionConfig {
        SessionConfig {
            identity: Identity::from_secrets([seed; 32], [seed.wrapping_add(1); 32]),
            name: name.into(),
            platform: "linux".into(),
            trust: Arc::new(Mutex::new(MemoryTrustStore::default())),
            lockout: Arc::new(Mutex::new(LockoutTable::default())),
            tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
            pin: Some(tetherly_core::pin::parse_pin("25170394").unwrap()),
            pin_created_ms: SystemClock.unix_ms(),
            clock: Arc::new(SystemClock),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            hello_override: None,
            resume_only: false,
            screen_only: false,
            caps: None,
            is_relayed: false,
        }
    }

    #[tokio::test]
    async fn rekey_preserves_300_plus_in_flight_frames_in_order() {
        const BURST_FRAMES: u64 = 350;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (burst_sent_tx, burst_sent_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            let mut sess = accept_session(stream, peer, &test_cfg(0x41, "server"))
                .await
                .unwrap();
            for seq in 0..BURST_FRAMES {
                sess.send_inner(ping(seq)).await.unwrap();
            }
            let _ = burst_sent_tx.send(());

            // Now read the initiator's post-rekey ping (triggers accept_rekey_start on m1).
            let final_ping = sess.recv_inner().await.unwrap();
            assert_eq!(final_ping.ty, TYPE_PING);
            assert_eq!(decode_unix_ms(&final_ping.payload), Some(9_999));
            sess.send_inner(pong(9_999)).await.unwrap();
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let mut sess = dial_session(stream, addr, &test_cfg(0x51, "client"))
            .await
            .unwrap();
        burst_sent_rx.await.unwrap();

        // Trigger initiator rekey while 350 old-transport frames are already queued in flight.
        sess.debug_force_rekey_due();
        for expected in 0..BURST_FRAMES {
            let frame = sess.recv_inner().await.unwrap();
            assert_eq!(frame.ty, TYPE_PING);
            assert_eq!(
                decode_unix_ms(&frame.payload),
                Some(expected),
                "in-flight frame delivered out of order during rekey"
            );
        }
        assert_eq!(sess.pending.len(), 0);
        assert_eq!(sess.pending_bytes, 0);

        sess.send_inner(ping(9_999)).await.unwrap();
        let reply = sess.recv_inner().await.unwrap();
        assert_eq!(reply.ty, TYPE_PONG);
        assert_eq!(decode_unix_ms(&reply.payload), Some(9_999));

        server.await.unwrap();
    }

    async fn trusted_raw_responder(
        stream: TcpStream,
        server_id: &Identity,
        server_hello: &Hello,
    ) -> (
        tokio::net::tcp::OwnedReadHalf,
        tokio::net::tcp::OwnedWriteHalf,
        NoiseTransport,
        Hello,
    ) {
        let (mut reader, mut writer) = stream.into_split();
        let client_bytes = read_len_prefixed(&mut reader).await.unwrap();
        let client_hello = Hello::from_bytes(&client_bytes).unwrap();
        write_len_prefixed(&mut writer, &server_hello.to_canonical_bytes().unwrap())
            .await
            .unwrap();

        let p = prologue(server_hello, &client_hello).unwrap();
        let mut hs = NoiseHandshake::responder(server_id, &p).unwrap();
        let m1 = read_len_prefixed(&mut reader).await.unwrap();
        hs.read_message(&m1).unwrap();
        let m2 = hs.write_message(b"").unwrap();
        write_len_prefixed(&mut writer, &m2).await.unwrap();
        (reader, writer, hs.into_transport().unwrap(), client_hello)
    }

    #[tokio::test]
    async fn send_survives_over_300_inflight_data_frames_across_rekey() {
        let server_cfg = test_cfg(0x91, "srv");
        let server_hello = server_cfg
            .identity
            .hello("srv", "linux", &["notify", "screen"]);
        let client_cfg = test_cfg(0x92, "cli");
        {
            let mut store = client_cfg.trust.lock().unwrap();
            commit_trust(
                &mut *store,
                &server_hello,
                SystemClock.unix_ms(),
                "srv".into(),
            )
            .unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_id = server_cfg.identity.clone();
        let server_hello_bg = server_hello.clone();
        let client_n_pk = *client_cfg.identity.n_pk();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut r, mut w, mut tr, server_client_hello) =
                trusted_raw_responder(stream, &server_id, &server_hello_bg).await;
            let mut tr_reader = TaggedReader::new();

            // Wait for initiator's rekey m1, then pump 400 old-transport DATA frames before m2.
            let (tag, m1) = tr_reader.read_tagged(&mut r).await.unwrap();
            assert_eq!(tag, TAG_REKEY);
            for i in 1..=400u64 {
                let mut f = ping(i);
                f.msg_id = i;
                let ct = tr.encrypt(&f.encode().unwrap()).unwrap();
                write_tagged(&mut w, TAG_DATA, &ct).await.unwrap();
            }

            let p = prologue(&server_hello_bg, &server_client_hello).unwrap();
            let mut hs = NoiseHandshake::responder(&server_id, &p).unwrap();
            hs.read_message(&m1).unwrap();
            assert_eq!(hs.remote_static(), Some(client_n_pk.as_slice()));
            let m2 = hs.write_message(b"").unwrap();
            let mut new_tr = hs.into_transport().unwrap();
            write_tagged(&mut w, TAG_REKEY, &m2).await.unwrap();

            // Read client's post-rekey frame under the new transport and reply under new transport.
            let (tag, body) = tr_reader.read_tagged(&mut r).await.unwrap();
            assert_eq!(tag, TAG_DATA);
            let plain = new_tr.decrypt(&body).unwrap();
            let post_req = InnerFrame::decode(&plain).unwrap();
            assert_eq!(post_req.ty, TYPE_PING);

            let mut ack = pong(999);
            ack.msg_id = 401;
            let ack_ct = new_tr.encrypt(&ack.encode().unwrap()).unwrap();
            write_tagged(&mut w, TAG_DATA, &ack_ct).await.unwrap();
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let mut sess = dial_session(stream, addr, &client_cfg).await.unwrap();
        sess.debug_force_rekey_due();
        sess.send_inner(ping(999)).await.unwrap();

        for expected in 1..=400u64 {
            let f = sess.recv_inner().await.unwrap();
            assert_eq!(f.ty, TYPE_PING);
            assert_eq!(decode_unix_ms(&f.payload), Some(expected));
        }
        let reply = sess.recv_inner().await.unwrap();
        assert_eq!(reply.ty, TYPE_PONG);
        assert_eq!(decode_unix_ms(&reply.payload), Some(999));

        server.await.unwrap();
    }

    #[tokio::test]
    async fn recv_delivers_over_300_inflight_data_frames_while_rekey_completes() {
        let server_cfg = test_cfg(0x95, "srv2");
        let server_hello = server_cfg
            .identity
            .hello("srv2", "linux", &["notify", "screen"]);
        let client_cfg = test_cfg(0x96, "cli2");
        {
            let mut store = client_cfg.trust.lock().unwrap();
            commit_trust(
                &mut *store,
                &server_hello,
                SystemClock.unix_ms(),
                "srv2".into(),
            )
            .unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_id = server_cfg.identity.clone();
        let server_hello_bg = server_hello.clone();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut r, mut w, mut tr, server_client_hello) =
                trusted_raw_responder(stream, &server_id, &server_hello_bg).await;
            let mut tr_reader = TaggedReader::new();

            let (tag, m1) = tr_reader.read_tagged(&mut r).await.unwrap();
            assert_eq!(tag, TAG_REKEY);
            for i in 1..=400u64 {
                let mut f = ping(i);
                f.msg_id = i;
                let ct = tr.encrypt(&f.encode().unwrap()).unwrap();
                write_tagged(&mut w, TAG_DATA, &ct).await.unwrap();
            }

            let p = prologue(&server_hello_bg, &server_client_hello).unwrap();
            let mut hs = NoiseHandshake::responder(&server_id, &p).unwrap();
            hs.read_message(&m1).unwrap();
            let m2 = hs.write_message(b"").unwrap();
            let mut new_tr = hs.into_transport().unwrap();
            write_tagged(&mut w, TAG_REKEY, &m2).await.unwrap();

            let mut after = pong(777);
            after.msg_id = 401;
            let after_ct = new_tr.encrypt(&after.encode().unwrap()).unwrap();
            write_tagged(&mut w, TAG_DATA, &after_ct).await.unwrap();
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let mut sess = dial_session(stream, addr, &client_cfg).await.unwrap();
        sess.debug_force_rekey_due();

        for expected in 1..=400u64 {
            let f = sess.recv_inner().await.unwrap();
            assert_eq!(f.ty, TYPE_PING);
            assert_eq!(decode_unix_ms(&f.payload), Some(expected));
        }
        let after = sess.recv_inner().await.unwrap();
        assert_eq!(after.ty, TYPE_PONG);
        assert_eq!(decode_unix_ms(&after.payload), Some(777));

        server.await.unwrap();
    }

    #[tokio::test]
    async fn ik_confirm_rejects_replayed_hello_and_m1() {
        let mut server_cfg = test_cfg(0xa1, "server");
        let client_cfg = test_cfg(0xa2, "client");
        let server_hello = server_cfg.hello();
        let client_hello = client_cfg.hello();
        assert!(supports_ik_confirm(&server_hello, &client_hello));

        // Pre-trust client on server so the resume Noise IK path runs.
        {
            let mut store = server_cfg.trust.lock().unwrap();
            commit_trust(
                &mut *store,
                &client_hello,
                SystemClock.unix_ms(),
                "client".into(),
            )
            .unwrap();
        }
        server_cfg.pin = None;

        // Build a legitimate recorded `Hello_A || m1` from A targeting server's static key.
        let p = prologue(&client_hello, &server_hello).unwrap();
        let mut recorded_hs =
            NoiseHandshake::initiator(&client_cfg.identity, server_cfg.identity.n_pk(), &p)
                .unwrap();
        let recorded_m1 = recorded_hs.write_message(b"").unwrap();
        let recorded_hello_bytes = client_hello.to_canonical_bytes().unwrap();

        // Case 1: attacker replays `Hello_A || m1` and sends a forged TAG_DATA confirm frame.
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let addr = listener.local_addr().unwrap();
        let sc = server_cfg.clone();
        let l1 = listener.clone();
        let server_task = tokio::spawn(async move {
            let (stream, peer) = l1.accept().await.unwrap();
            accept_session(stream, peer, &sc).await
        });

        let mut atk = TcpStream::connect(addr).await.unwrap();
        write_len_prefixed(&mut atk, &recorded_hello_bytes)
            .await
            .unwrap();
        let _server_hello_wire = read_len_prefixed(&mut atk).await.unwrap();
        write_len_prefixed(&mut atk, &recorded_m1).await.unwrap();
        let _server_m2 = read_len_prefixed(&mut atk).await.unwrap();
        // Without A's private keys, attacker cannot produce valid AEAD tag over b"".
        write_tagged(&mut atk, TAG_DATA, &[0xde; 16]).await.unwrap();

        let err = match server_task.await.unwrap() {
            Ok(_) => panic!("replayed Hello_A || m1 must be rejected by IK key confirmation"),
            Err(e) => e,
        };
        assert!(
            matches!(err, NetError::Crypto(_) | NetError::Handshake),
            "expected crypto/handshake error on forged confirm, got {err:?}"
        );

        // Case 2: attacker replays `Hello_A || m1` and drops connection without sending confirm.
        let sc2 = server_cfg.clone();
        let server_task2 = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            accept_session(stream, peer, &sc2).await
        });
        let mut atk2 = TcpStream::connect(addr).await.unwrap();
        write_len_prefixed(&mut atk2, &recorded_hello_bytes)
            .await
            .unwrap();
        let _ = read_len_prefixed(&mut atk2).await.unwrap();
        write_len_prefixed(&mut atk2, &recorded_m1).await.unwrap();
        let _ = read_len_prefixed(&mut atk2).await.unwrap();
        drop(atk2);

        assert!(
            server_task2.await.unwrap().is_err(),
            "replayed Hello_A || m1 closing before key confirmation must be rejected"
        );
    }

    #[tokio::test]
    async fn rekey_with_ik_confirm_rejects_replayed_initial_m1() {
        let mut server_cfg = test_cfg(0xb1, "server");
        let client_cfg = test_cfg(0xb2, "client");
        let server_hello = server_cfg.hello();
        let client_hello = client_cfg.hello();
        {
            let mut store = server_cfg.trust.lock().unwrap();
            commit_trust(
                &mut *store,
                &client_hello,
                SystemClock.unix_ms(),
                "client".into(),
            )
            .unwrap();
        }
        server_cfg.pin = None;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sc = server_cfg.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            let mut sess = accept_session(stream, peer, &sc).await.unwrap();
            // Responder reads the replayed initial `m1` framed as `TAG_REKEY`.
            sess.recv_inner().await
        });

        // Raw honest initiator performs initial IK + confirm, saving `m1`.
        let stream = TcpStream::connect(addr).await.unwrap();
        let (mut r, mut w) = stream.into_split();
        write_len_prefixed(&mut w, &client_hello.to_canonical_bytes().unwrap())
            .await
            .unwrap();
        let _srv_hello = read_len_prefixed(&mut r).await.unwrap();

        let base_p = prologue(&client_hello, &server_hello).unwrap();
        let mut hs =
            NoiseHandshake::initiator(&client_cfg.identity, server_cfg.identity.n_pk(), &base_p)
                .unwrap();
        let initial_m1 = hs.write_message(b"").unwrap();
        write_len_prefixed(&mut w, &initial_m1).await.unwrap();
        let m2 = read_len_prefixed(&mut r).await.unwrap();
        hs.read_message(&m2).unwrap();
        let mut tr = hs.into_transport().unwrap();
        // Send valid IK key confirmation.
        let confirm_ct = tr.encrypt(b"").unwrap();
        write_tagged(&mut w, TAG_DATA, &confirm_ct).await.unwrap();

        // Now replay `initial_m1` (built with `base_p`, not `SHA256(base_p || hh)`) as `TAG_REKEY`.
        write_tagged(&mut w, TAG_REKEY, &initial_m1).await.unwrap();

        let err = server
            .await
            .unwrap()
            .expect_err("responder must reject replayed initial m1 on TAG_REKEY");
        assert!(
            matches!(err, NetError::Crypto(_) | NetError::Handshake),
            "expected crypto/handshake failure for unbound rekey prologue, got {err:?}"
        );
    }

    #[tokio::test]
    async fn relayed_session_isolates_lockout_from_synthetic_ip_and_tcp_limiter() {
        let mut host_cfg = test_cfg(0xc1, "host");
        host_cfg.is_relayed = true;
        let synth_addr: SocketAddr = "127.254.0.1:25000".parse().unwrap();

        // Fail PIN 5 times as peer1 over relayed synthetic IP.
        let peer1_id = Identity::from_secrets([0xc2; 32], [0xc3; 32]);
        for _ in 0..tetherly_core::session::PIN_MAX_FAILS {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hc = host_cfg.clone();
            let srv = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                accept_session(stream, synth_addr, &hc).await
            });
            let mut p1_cfg = test_cfg(0xc2, "peer1");
            p1_cfg.identity = peer1_id.clone();
            p1_cfg.pin = Some(tetherly_core::pin::parse_pin("00000000").unwrap());
            let stream = TcpStream::connect(addr).await.unwrap();
            let _ = dial_session(stream, addr, &p1_cfg).await;
            let _ = srv.await.unwrap();
        }

        // peer1 is locked by DeviceId, NOT by synthetic IP 127.254.0.1.
        {
            let table = host_cfg.lockout.lock().unwrap();
            assert!(table.check(Some(peer1_id.device_id()), None, host_cfg.now_ms()));
            assert!(
                !table.check(None, Some(synth_addr.ip()), host_cfg.now_ms()),
                "relayed failures must not lock the shared synthetic IP 127.254.0.1"
            );
        }
        // Relayed accept must not populate LAN TcpLimiter buckets.
        assert_eq!(
            host_cfg.tcp_limiter.lock().unwrap().len(),
            0,
            "is_relayed accept must not collide with LAN TcpLimiter buckets"
        );

        // A second distinct legitimate peer arriving on the same synthetic IP succeeds!
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hc = host_cfg.clone();
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            accept_session(stream, synth_addr, &hc).await
        });
        let peer2_cfg = test_cfg(0xc4, "peer2");
        let stream = TcpStream::connect(addr).await.unwrap();
        let cli_sess = dial_session(stream, addr, &peer2_cfg).await.unwrap();
        let srv_sess = srv.await.unwrap().unwrap();
        assert_eq!(cli_sess.peer_id, *host_cfg.identity.device_id());
        assert_eq!(srv_sess.peer_id, *peer2_cfg.identity.device_id());
    }
}
