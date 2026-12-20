// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Phone -> Desktop Reverse-Mirror + Reverse Control (`45717` signaling + `45720` H.264 push + `45719` reverse input).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tetherly_core::frame::{decode_unix_ms, ping, pong, InnerFrame, TYPE_PING};
use tetherly_core::input_tunnel::InputTunnelValidator;
use tetherly_core::liveness::Liveness;
use tetherly_core::ports::{Clock, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::{
    input_units_cap, session_cap, ControlMsg, InputEvent, InputKind, PixelFormat,
    RemoteSessionCloseFrame, RemoteSessionDirection, RemoteSessionReason,
    RemoteSessionRequestFrame, RemoteSessionRespFrame, ScreenAudioFrame, ScreenFrame, ScreenRect,
    TcpLimiter, AUDIO_CODEC_PCM_S16LE, INPUT_ROLE_TARGET_CAP, INPUT_TOUCH_CAP, INPUT_UNICODE_CAP,
    MOBILE_ACTIONS_CAP, SCREEN_AUDIO_CAP, SCREEN_COMPRESS_H264, SCREEN_ROLE_SOURCE_CAP,
    TYPE_SCREEN_CONTROL,
};
use tetherly_net::relay::RelayChannel;
use tetherly_net::session::{dial_session, ActiveSession, SessionConfig, HANDSHAKE_TIMEOUT};
use tokio::sync::mpsc;
use tracing::warn;

use crate::client::SessionHandle;

pub const MIRROR_IDLE: i32 = 0;
pub const MIRROR_CONNECTING: i32 = 1;
pub const MIRROR_STREAMING: i32 = 2;
pub const MIRROR_ERROR: i32 = 3;

const SIGNAL_TIMEOUT: Duration = Duration::from_secs(6);
const CHANNEL_DIAL_TIMEOUT: Duration = Duration::from_secs(6);
const TEARDOWN_SEND_TIMEOUT: Duration = Duration::from_millis(300);
const OUTBOUND_SLOT_CAP: usize = 2;
const AUDIO_OUTBOUND_CAP: usize = 32;
const INPUT_INBOX_CAP: usize = 256;
const SUBCHANNEL_PING_INTERVAL: Duration = Duration::from_secs(5);
const SUBCHANNEL_LIVENESS_DEADLINE: Duration = Duration::from_secs(15);

static NEXT_MIRROR_SID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorHostConfig {
    pub width: u32,
    pub height: u32,
    pub allow_control: bool,
    pub pull_session_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EncoderDirective {
    pub request_idr: bool,
    pub bitrate_kbps: Option<u32>,
    pub fps: Option<u8>,
    pub scale_pct: Option<u8>,
    pub stop: bool,
}

impl EncoderDirective {
    pub fn is_empty(&self) -> bool {
        !self.request_idr
            && self.bitrate_kbps.is_none()
            && self.fps.is_none()
            && self.scale_pct.is_none()
            && !self.stop
    }

    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "request_idr": self.request_idr,
            "bitrate_kbps": self.bitrate_kbps,
            "fps": self.fps,
            "scale_pct": self.scale_pct,
            "stop": self.stop,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundControlEvent {
    Move {
        x: i32,
        y: i32,
    },
    Button {
        mask: u8,
        down: bool,
    },
    Wheel {
        dx: i16,
        dy: i16,
    },
    Key {
        code: u16,
        down: bool,
        mods: u8,
    },
    Unicode {
        codepoint: u32,
    },
    Touch {
        pointer_id: u8,
        action: u8,
        x: i32,
        y: i32,
        pressure: u16,
    },
    DeviceAction {
        action: u8,
    },
    Enter,
    Leave,
}

impl InboundControlEvent {
    pub fn to_json_value(&self) -> serde_json::Value {
        match *self {
            Self::Move { x, y } => serde_json::json!({
                "kind": "move",
                "x": x,
                "y": y,
            }),
            Self::Button { mask, down } => serde_json::json!({
                "kind": "button",
                "mask": mask,
                "down": down,
            }),
            Self::Wheel { dx, dy } => serde_json::json!({
                "kind": "wheel",
                "dx": dx,
                "dy": dy,
            }),
            Self::Key { code, down, mods } => serde_json::json!({
                "kind": "key",
                "code": code,
                "down": down,
                "mods": mods,
            }),
            Self::Unicode { codepoint } => serde_json::json!({
                "kind": "unicode",
                "codepoint": codepoint,
            }),
            Self::Touch {
                pointer_id,
                action,
                x,
                y,
                pressure,
            } => serde_json::json!({
                "kind": "touch",
                "pointer_id": pointer_id,
                "action": action,
                "x": x,
                "y": y,
                "pressure": pressure,
            }),
            Self::DeviceAction { action } => serde_json::json!({
                "kind": "device_action",
                "action": action,
            }),
            Self::Enter => serde_json::json!({
                "kind": "enter",
            }),
            Self::Leave => serde_json::json!({
                "kind": "leave",
            }),
        }
    }

    fn from_input_kind(kind: InputKind) -> Option<Self> {
        match kind {
            InputKind::Move { x, y } => Some(Self::Move { x, y }),
            InputKind::Button { mask, down } => Some(Self::Button { mask, down }),
            InputKind::Wheel { dx, dy } => Some(Self::Wheel { dx, dy }),
            InputKind::Key { code, down, mods } => Some(Self::Key { code, down, mods }),
            InputKind::Unicode { codepoint } => Some(Self::Unicode { codepoint }),
            InputKind::Touch {
                pointer_id,
                action,
                x,
                y,
                pressure,
            } => Some(Self::Touch {
                pointer_id,
                action,
                x,
                y,
                pressure,
            }),
            InputKind::DeviceAction { action } => Some(Self::DeviceAction { action }),
            InputKind::Enter => Some(Self::Enter),
            InputKind::Leave => Some(Self::Leave),
            InputKind::ClipHint => None,
        }
    }
}

struct PendingH264Frame {
    width: u32,
    height: u32,
    is_idr: bool,
    annex_b: Vec<u8>,
}

struct MirrorShared {
    state: AtomicI32,
    last_error: Mutex<Option<String>>,
    outbound_slot: Mutex<VecDeque<PendingH264Frame>>,
    outbound_notify: tokio::sync::Notify,
    audio_seq: AtomicU64,
    audio_tx: mpsc::Sender<InnerFrame>,
    directive: Mutex<EncoderDirective>,
    inputs: Mutex<VecDeque<InboundControlEvent>>,
    stop: AtomicBool,
    stop_notify: tokio::sync::Notify,
}

#[derive(Clone)]
pub struct MirrorHostHandle {
    shared: Arc<MirrorShared>,
}

impl MirrorHostHandle {
    pub fn start(
        session: &SessionHandle,
        cfg: MirrorHostConfig,
    ) -> Result<MirrorHostHandle, String> {
        if session.active_route().is_none() {
            return Err("no active control session".to_string());
        }
        let peer_id = session
            .connected_peer()
            .ok_or_else(|| "peer not connected".to_string())?;
        if cfg.width == 0 || cfg.height == 0 {
            return Err("mirror screen dimensions must be non-zero".to_string());
        }

        let is_pull = cfg.pull_session_id.is_some();
        let session_id = match &cfg.pull_session_id {
            Some(sid) => InputTunnelValidator::validate_session_id(sid)
                .map_err(|_| "invalid pull_session_id".to_string())?,
            None => {
                let n = NEXT_MIRROR_SID.fetch_add(1, Ordering::Relaxed);
                format!("mirror-{}-{n}", SystemClock.unix_ms())
            }
        };

        let (audio_tx, audio_rx) = mpsc::channel::<InnerFrame>(AUDIO_OUTBOUND_CAP);
        let shared = Arc::new(MirrorShared {
            state: AtomicI32::new(MIRROR_CONNECTING),
            last_error: Mutex::new(None),
            outbound_slot: Mutex::new(VecDeque::with_capacity(OUTBOUND_SLOT_CAP)),
            outbound_notify: tokio::sync::Notify::new(),
            audio_seq: AtomicU64::new(0),
            audio_tx,
            directive: Mutex::new(EncoderDirective::default()),
            inputs: Mutex::new(VecDeque::with_capacity(INPUT_INBOX_CAP)),
            stop: AtomicBool::new(false),
            stop_notify: tokio::sync::Notify::new(),
        });

        let handle = MirrorHostHandle {
            shared: shared.clone(),
        };
        let sess_handle = session.clone();
        session.runtime().spawn(async move {
            run_mirror_host(
                sess_handle,
                shared,
                peer_id,
                session_id,
                cfg,
                is_pull,
                audio_rx,
            )
            .await;
        });
        Ok(handle)
    }

    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.stop_notify.notify_waiters();
        self.shared.outbound_notify.notify_waiters();
    }

    pub fn state_code(&self) -> i32 {
        self.shared.state.load(Ordering::Acquire)
    }

    pub fn last_error(&self) -> Option<String> {
        self.shared
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Push one encoded Annex-B H.264 frame into the bounded depth-2 outbound slot.
    /// On backpressure, drops the oldest non-IDR frame (if any) and sets `request_idr`.
    pub fn push_h264_frame(&self, width: u32, height: u32, is_idr: bool, annex_b: Vec<u8>) -> bool {
        if self.shared.stop.load(Ordering::Acquire)
            || self.shared.state.load(Ordering::Acquire) != MIRROR_STREAMING
            || width == 0
            || height == 0
            || annex_b.is_empty()
        {
            return false;
        }
        let mut backpressure = false;
        {
            let mut slot = self
                .shared
                .outbound_slot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if slot.len() >= OUTBOUND_SLOT_CAP {
                if let Some(pos) = slot.iter().position(|f| !f.is_idr) {
                    slot.remove(pos);
                } else {
                    slot.pop_front();
                }
                backpressure = true;
            }
            slot.push_back(PendingH264Frame {
                width,
                height,
                is_idr,
                annex_b,
            });
        }
        if backpressure {
            let mut dir = self
                .shared
                .directive
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            dir.request_idr = true;
        }
        self.shared.outbound_notify.notify_one();
        true
    }

    /// Push one PCM S16LE audio chunk onto the bounded screen outbound queue.
    /// Drops silently when the queue is full so H.264 video remains ultra-low-latency.
    pub fn push_audio(&self, pts_us: u64, sample_rate: u32, channels: u8, pcm: &[u8]) -> bool {
        if self.shared.stop.load(Ordering::Acquire)
            || self.shared.state.load(Ordering::Acquire) != MIRROR_STREAMING
            || pcm.is_empty()
            || !(8_000..=192_000).contains(&sample_rate)
            || !(1..=2).contains(&channels)
            || pcm.len() % (channels as usize * 2) != 0
        {
            return false;
        }
        let seq = self.shared.audio_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let audio = ScreenAudioFrame {
            seq,
            pts_us,
            sample_rate,
            channels,
            codec: AUDIO_CODEC_PCM_S16LE,
            pcm: pcm.to_vec(),
        };
        let Ok(frame) = audio.to_frame() else {
            return false;
        };
        self.shared.audio_tx.try_send(frame).is_ok()
    }

    /// Drain pending encoder directives as JSON, or `""` when none are pending.
    pub fn take_directive_json(&self) -> String {
        let dir = {
            let mut guard = self
                .shared
                .directive
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        if dir.is_empty() {
            String::new()
        } else {
            dir.to_json_value().to_string()
        }
    }

    /// Drain inbound reverse-control events as a JSON array, or `""` when empty.
    pub fn take_inputs_json(&self) -> String {
        let events: Vec<InboundControlEvent> = {
            let mut guard = self.shared.inputs.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain(..).collect()
        };
        if events.is_empty() {
            String::new()
        } else {
            let arr: Vec<serde_json::Value> = events
                .iter()
                .map(InboundControlEvent::to_json_value)
                .collect();
            serde_json::to_string(&arr).unwrap_or_default()
        }
    }
}

fn set_mirror_error(shared: &MirrorShared, msg: impl Into<String>) {
    *shared.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.into());
    shared.state.store(MIRROR_ERROR, Ordering::Release);
}

fn push_inbound_event(shared: &MirrorShared, ev: InboundControlEvent) {
    let mut guard = shared.inputs.lock().unwrap_or_else(|e| e.into_inner());
    if let InboundControlEvent::Move { .. } = ev {
        if let Some(InboundControlEvent::Move { .. }) = guard.back() {
            *guard.back_mut().expect("non-empty") = ev;
            return;
        }
    }
    if guard.len() >= INPUT_INBOX_CAP {
        if let Some(pos) = guard
            .iter()
            .position(|e| matches!(e, InboundControlEvent::Move { .. }))
        {
            guard.remove(pos);
        } else {
            guard.pop_front();
        }
    }
    guard.push_back(ev);
}

async fn dial_subchannel(
    session: &SessionHandle,
    channel: RelayChannel,
    port: u16,
    cfg: &SessionConfig,
    expected_peer: &tetherly_core::DeviceId,
) -> Result<ActiveSession, String> {
    let (stream, peer_addr) = session
        .open_subchannel_stream(channel, port, CHANNEL_DIAL_TIMEOUT)
        .await?;
    let sess = dial_session(stream, peer_addr, cfg)
        .await
        .map_err(|e| format!("handshake {peer_addr}: {e}"))?;
    if &sess.peer_id != expected_peer {
        return Err("peer identity mismatch on mirror subchannel".to_string());
    }
    Ok(sess)
}

struct StopDirectiveGuard {
    shared: Arc<MirrorShared>,
    armed: bool,
}

impl Drop for StopDirectiveGuard {
    fn drop(&mut self) {
        if self.armed {
            self.shared
                .directive
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stop = true;
        }
    }
}

async fn run_mirror_host(
    session: SessionHandle,
    shared: Arc<MirrorShared>,
    peer_id: tetherly_core::DeviceId,
    session_id: String,
    cfg: MirrorHostConfig,
    is_pull: bool,
    audio_rx: mpsc::Receiver<InnerFrame>,
) {
    let mut guard = StopDirectiveGuard {
        shared: shared.clone(),
        armed: true,
    };
    let outcome = run_mirror_host_inner(
        &session,
        &shared,
        peer_id,
        &session_id,
        cfg,
        is_pull,
        audio_rx,
    )
    .await;

    // Emit stop before publishing MIRROR_ERROR/MIRROR_IDLE so callers never observe
    // a terminal mirror state without seeing `stop: true` in `take_directive_json()`.
    {
        let mut dir = shared.directive.lock().unwrap_or_else(|e| e.into_inner());
        dir.stop = true;
    }
    guard.armed = false;

    match outcome {
        Err(err) if !shared.stop.load(Ordering::Acquire) => {
            set_mirror_error(&shared, err);
        }
        _ => {
            shared.state.store(MIRROR_IDLE, Ordering::Release);
        }
    }
}

async fn run_mirror_host_inner(
    session: &SessionHandle,
    shared: &Arc<MirrorShared>,
    peer_id: tetherly_core::DeviceId,
    session_id: &str,
    cfg: MirrorHostConfig,
    is_pull: bool,
    mut audio_rx: mpsc::Receiver<InnerFrame>,
) -> Result<(), String> {
    let initial_epoch = session.subchannel_epoch();
    let drop_notify = session.subchannel_reset_notify();

    if is_pull {
        let resp = RemoteSessionRespFrame {
            session_id: session_id.to_string(),
            accepted: true,
            reject_reason: None,
            screen_width: cfg.width,
            screen_height: cfg.height,
            keymap_profile: Some("identity".to_string()),
            timestamp_ms: SystemClock.unix_ms(),
        };
        let frame = resp
            .to_frame()
            .map_err(|_| "encode mirror accept failed".to_string())?;
        if !session.send_control_frame(frame) {
            return Err("control session not connected".to_string());
        }
    } else {
        let req = RemoteSessionRequestFrame {
            session_id: session_id.to_string(),
            client_device_id: session.identity().device_id().as_str().to_string(),
            reason: RemoteSessionReason::UserInitiated,
            timestamp_ms: SystemClock.unix_ms(),
            direction: Some(RemoteSessionDirection::PushMirror),
            allow_control: Some(cfg.allow_control),
            screen_width: Some(cfg.width),
            screen_height: Some(cfg.height),
            keymap_profile: Some("identity".to_string()),
        };
        let frame = req
            .to_frame()
            .map_err(|_| "encode mirror request failed".to_string())?;
        if !session.send_control_frame(frame) {
            return Err("control session not connected".to_string());
        }
        let stop_fut = shared.stop_notify.notified();
        tokio::pin!(stop_fut);
        stop_fut.as_mut().enable();
        if shared.stop.load(Ordering::Acquire) {
            send_close(session, session_id, "mirror stopped");
            return Ok(());
        }
        let drop_fut = drop_notify.notified();
        tokio::pin!(drop_fut);
        drop_fut.as_mut().enable();
        if session.subchannel_epoch() != initial_epoch {
            return Err("control session dropped".to_string());
        }
        let resp = tokio::select! {
            _ = &mut stop_fut => {
                send_close(session, session_id, "mirror stopped");
                return Ok(());
            }
            _ = &mut drop_fut => {
                return Err("control session dropped".to_string());
            }
            res = session.wait_remote_resp(session_id, SIGNAL_TIMEOUT) => res,
        };
        let Some(resp) = resp else {
            send_close(session, session_id, "request timeout");
            return Err("mirror session request timed out".to_string());
        };
        if !resp.accepted {
            let reason = resp.reject_reason.unwrap_or_else(|| "rejected".to_string());
            return Err(format!("mirror session rejected: {reason}"));
        }
    }

    let hb_guard = session.enter_remote_session(session_id);

    let ports = session.peer_ports();
    let sid_cap = session_cap(session_id);

    let screen_cfg = SessionConfig {
        identity: session.identity().clone(),
        name: session.device_name().to_string(),
        platform: session.platform().to_string(),
        trust: session.trust(),
        lockout: Arc::new(Mutex::new(LockoutTable::default())),
        tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: true,
        is_relayed: false,
        caps: Some(vec![
            "screen".into(),
            "screencodecs=h264".into(),
            SCREEN_ROLE_SOURCE_CAP.into(),
            SCREEN_AUDIO_CAP.into(),
            sid_cap.clone(),
        ]),
    };

    let stop_fut = shared.stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();
    if shared.stop.load(Ordering::Acquire) {
        send_close(session, session_id, "mirror stopped");
        return Ok(());
    }
    let drop_fut = drop_notify.notified();
    tokio::pin!(drop_fut);
    drop_fut.as_mut().enable();
    if session.subchannel_epoch() != initial_epoch {
        return Err("control session dropped".to_string());
    }
    let mut screen_sess = tokio::select! {
        _ = &mut stop_fut => {
            send_close(session, session_id, "mirror stopped");
            return Ok(());
        }
        _ = &mut drop_fut => {
            return Err("control session dropped".to_string());
        }
        res = dial_subchannel(session, RelayChannel::Screen, ports.screen_port, &screen_cfg, &peer_id) => match res {
            Ok(s) => s,
            Err(e) => {
                send_close(session, session_id, "mirror screen dial failed");
                return Err(e);
            }
        }
    };

    let mut input_sess: Option<ActiveSession> = if cfg.allow_control {
        let input_cfg = SessionConfig {
            identity: session.identity().clone(),
            name: session.device_name().to_string(),
            platform: session.platform().to_string(),
            trust: session.trust(),
            lockout: Arc::new(Mutex::new(LockoutTable::default())),
            tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
            pin: None,
            pin_created_ms: 0,
            clock: Arc::new(SystemClock),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            hello_override: None,
            resume_only: true,
            screen_only: false,
            is_relayed: false,
            caps: Some(vec![
                "input".into(),
                input_units_cap(),
                INPUT_UNICODE_CAP.into(),
                INPUT_TOUCH_CAP.into(),
                MOBILE_ACTIONS_CAP.into(),
                INPUT_ROLE_TARGET_CAP.into(),
                sid_cap,
            ]),
        };
        let stop_fut = shared.stop_notify.notified();
        tokio::pin!(stop_fut);
        stop_fut.as_mut().enable();
        if shared.stop.load(Ordering::Acquire) {
            send_close(session, session_id, "mirror stopped");
            return Ok(());
        }
        let drop_fut = drop_notify.notified();
        tokio::pin!(drop_fut);
        drop_fut.as_mut().enable();
        if session.subchannel_epoch() != initial_epoch {
            send_close(session, session_id, "control session dropped");
            return Err("control session dropped".to_string());
        }
        tokio::select! {
            _ = &mut stop_fut => {
                send_close(session, session_id, "mirror stopped");
                return Ok(());
            }
            _ = &mut drop_fut => {
                send_close(session, session_id, "control session dropped");
                return Err("control session dropped".to_string());
            }
            res = dial_subchannel(session, RelayChannel::Input, ports.input_port, &input_cfg, &peer_id) => match res {
                Ok(s) => Some(s),
                Err(e) => {
                    send_close(session, session_id, "mirror input dial failed");
                    return Err(e);
                }
            }
        }
    } else {
        None
    };

    {
        let mut dir = shared.directive.lock().unwrap_or_else(|e| e.into_inner());
        dir.request_idr = true;
    }
    shared.state.store(MIRROR_STREAMING, Ordering::Release);

    let close_notify = session.remote_close_notify();
    let clock = SystemClock;
    let start_mono = clock.monotonic_ms();
    let mut screen_liveness = Liveness::with(
        SUBCHANNEL_PING_INTERVAL,
        SUBCHANNEL_LIVENESS_DEADLINE,
        start_mono,
    );
    let mut input_liveness = Liveness::with(
        SUBCHANNEL_PING_INTERVAL,
        SUBCHANNEL_LIVENESS_DEADLINE,
        start_mono,
    );
    let mut liveness_tick = tokio::time::interval(SUBCHANNEL_PING_INTERVAL);
    liveness_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    liveness_tick.tick().await;
    let mut seq: u64 = 1;
    let mut fatal_err: Option<String> = None;

    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        // Flush pending H.264 frames.
        loop {
            let next_frame = {
                let mut slot = shared
                    .outbound_slot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                slot.pop_front()
            };
            let Some(pending) = next_frame else {
                break;
            };
            let w = pending.width.clamp(1, u16::MAX as u32) as u16;
            let h = pending.height.clamp(1, u16::MAX as u32) as u16;
            let Ok(rect) = ScreenRect::new(0, 0, w, h) else {
                continue;
            };
            let sf = ScreenFrame {
                seq,
                rect,
                format: PixelFormat::Rgba8,
                codec_tag: SCREEN_COMPRESS_H264,
                stride: 0,
                bytes: pending.annex_b,
            };
            seq = seq.saturating_add(1);
            match sf.to_frames() {
                Ok(chunks) => {
                    for chunk in chunks {
                        if let Err(e) = screen_sess.send_bounded(chunk).await {
                            fatal_err = Some(format!("mirror screen send failed: {e}"));
                            break;
                        }
                    }
                }
                Err(e) => {
                    warn!(%e, "mirror frame encode skipped");
                }
            }
            if fatal_err.is_some() {
                break;
            }
        }
        if fatal_err.is_some() {
            break;
        }

        let stop_fut = shared.stop_notify.notified();
        tokio::pin!(stop_fut);
        stop_fut.as_mut().enable();
        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        let drop_fut = drop_notify.notified();
        tokio::pin!(drop_fut);
        drop_fut.as_mut().enable();
        if session.subchannel_epoch() != initial_epoch {
            fatal_err = Some("control session dropped".to_string());
            break;
        }

        let close_fut = close_notify.notified();
        tokio::pin!(close_fut);
        close_fut.as_mut().enable();
        if session.take_remote_close(session_id) {
            break;
        }

        let out_fut = shared.outbound_notify.notified();
        tokio::pin!(out_fut);
        out_fut.as_mut().enable();
        if !shared
            .outbound_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            continue;
        }

        tokio::select! {
            biased;
            _ = &mut stop_fut => {
                break;
            }
            _ = &mut drop_fut => {
                if session.subchannel_epoch() != initial_epoch {
                    fatal_err = Some("control session dropped".to_string());
                    break;
                }
            }
            _ = &mut close_fut => {
                if session.take_remote_close(session_id) {
                    break;
                }
            }
            inp_rx = recv_optional_input(&mut input_sess) => {
                match inp_rx {
                    Ok(frame) => {
                        input_liveness.on_inbound(clock.monotonic_ms());
                        if frame.ty == TYPE_PING {
                            let ts = decode_unix_ms(&frame.payload).unwrap_or(0);
                            if let Some(ref mut inp) = input_sess {
                                if let Err(e) = inp.send_bounded(pong(ts)).await {
                                    fatal_err = Some(format!("mirror input pong failed: {e}"));
                                    break;
                                }
                            }
                        } else if let Ok(ev) = InputEvent::from_frame(&frame) {
                            if let Some(ctrl) = InboundControlEvent::from_input_kind(ev.kind) {
                                push_inbound_event(shared, ctrl);
                            }
                        }
                    }
                    Err(e) => {
                        fatal_err = Some(format!("mirror input channel closed: {e}"));
                        break;
                    }
                }
            }
            _ = &mut out_fut => {}
            Some(audio_frame) = audio_rx.recv() => {
                if let Err(e) = screen_sess.send_bounded(audio_frame).await {
                    fatal_err = Some(format!("mirror audio send failed: {e}"));
                    break;
                }
            }
            scr_rx = screen_sess.recv_inner() => {
                match scr_rx {
                    Ok(frame) => {
                        screen_liveness.on_inbound(clock.monotonic_ms());
                        match handle_mirror_screen_inbound(shared, &mut screen_sess, frame).await {
                            Ok(true) => break,
                            Ok(false) => {}
                            Err(e) => {
                                fatal_err = Some(e);
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        fatal_err = Some(format!("mirror screen channel closed: {e}"));
                        break;
                    }
                }
            }
            _ = liveness_tick.tick() => {
                let now_mono = clock.monotonic_ms();
                if screen_liveness.is_expired(now_mono) {
                    fatal_err = Some("mirror screen channel liveness timed out".to_string());
                    break;
                }
                if input_sess.is_some() && input_liveness.is_expired(now_mono) {
                    fatal_err = Some("mirror input channel liveness timed out".to_string());
                    break;
                }
                let ts = clock.unix_ms();
                if let Err(e) = screen_sess.send_bounded(ping(ts)).await {
                    fatal_err = Some(format!("mirror screen ping failed: {e}"));
                    break;
                }
                if let Some(ref mut inp) = input_sess {
                    if let Err(e) = inp.send_bounded(ping(ts)).await {
                        fatal_err = Some(format!("mirror input ping failed: {e}"));
                        break;
                    }
                }
            }
        }
    }

    drop(hb_guard);
    let _ = tokio::time::timeout(TEARDOWN_SEND_TIMEOUT, async {
        send_close(session, session_id, "mirror stopped");
    })
    .await;

    match fatal_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

async fn recv_optional_input(
    input_sess: &mut Option<ActiveSession>,
) -> Result<InnerFrame, tetherly_net::NetError> {
    match input_sess {
        Some(sess) => sess.recv_inner().await,
        None => std::future::pending().await,
    }
}

async fn handle_mirror_screen_inbound(
    shared: &MirrorShared,
    screen_sess: &mut ActiveSession,
    frame: InnerFrame,
) -> Result<bool, String> {
    if frame.ty == TYPE_PING {
        let ts = decode_unix_ms(&frame.payload).unwrap_or(0);
        screen_sess
            .send_bounded(pong(ts))
            .await
            .map_err(|e| format!("mirror screen pong failed: {e}"))?;
        return Ok(false);
    }
    if frame.ty == TYPE_SCREEN_CONTROL {
        if let Ok(msg) = ControlMsg::from_frame(&frame) {
            let mut dir = shared.directive.lock().unwrap_or_else(|e| e.into_inner());
            match msg {
                ControlMsg::KeyframeRequest => {
                    dir.request_idr = true;
                }
                ControlMsg::SetStreamEncoder {
                    scale_pct,
                    fps,
                    bitrate_kbps,
                    ..
                } => {
                    if bitrate_kbps != 0 {
                        dir.bitrate_kbps = Some(bitrate_kbps as u32);
                    }
                    if fps != 0 {
                        dir.fps = Some(fps);
                    }
                    if scale_pct != 0 {
                        dir.scale_pct = Some(scale_pct);
                    }
                }
                ControlMsg::Stop => {
                    dir.stop = true;
                    return Ok(true);
                }
                _ => {}
            }
        }
    }
    Ok(false)
}

fn send_close(session: &SessionHandle, session_id: &str, reason: &str) {
    let close = RemoteSessionCloseFrame {
        session_id: session_id.to_string(),
        reason: reason.to_string(),
        timestamp_ms: SystemClock.unix_ms(),
    };
    if let Ok(f) = close.to_frame() {
        let _ = session.send_control_frame(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_coalescing_and_directive_json_format() {
        let (audio_tx, _audio_rx) = mpsc::channel(AUDIO_OUTBOUND_CAP);
        let shared = MirrorShared {
            state: AtomicI32::new(MIRROR_STREAMING),
            last_error: Mutex::new(None),
            outbound_slot: Mutex::new(VecDeque::new()),
            outbound_notify: tokio::sync::Notify::new(),
            audio_seq: AtomicU64::new(0),
            audio_tx,
            directive: Mutex::new(EncoderDirective {
                request_idr: true,
                bitrate_kbps: Some(2500),
                fps: Some(30),
                scale_pct: Some(75),
                stop: false,
            }),
            inputs: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(false),
            stop_notify: tokio::sync::Notify::new(),
        };
        push_inbound_event(&shared, InboundControlEvent::Move { x: 10, y: 20 });
        push_inbound_event(&shared, InboundControlEvent::Move { x: 30, y: 40 });
        push_inbound_event(
            &shared,
            InboundControlEvent::Touch {
                pointer_id: 0,
                action: 0,
                x: 100,
                y: 200,
                pressure: 512,
            },
        );
        push_inbound_event(&shared, InboundControlEvent::DeviceAction { action: 1 });

        let handle = MirrorHostHandle {
            shared: Arc::new(shared),
        };
        let inputs_str = handle.take_inputs_json();
        let inputs_val: serde_json::Value = serde_json::from_str(&inputs_str).unwrap();
        let arr = inputs_val.as_array().unwrap();
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[0]["kind"], "move");
        assert_eq!(arr[0]["x"], 30);
        assert_eq!(arr[1]["kind"], "touch");
        assert_eq!(arr[2]["kind"], "device_action");
        assert_eq!(handle.take_inputs_json(), "");

        let dir_str = handle.take_directive_json();
        let dir_val: serde_json::Value = serde_json::from_str(&dir_str).unwrap();
        assert_eq!(dir_val["request_idr"], true);
        assert_eq!(dir_val["bitrate_kbps"], 2500);
        assert_eq!(dir_val["fps"], 30);
        assert_eq!(dir_val["scale_pct"], 75);
        assert_eq!(dir_val["stop"], false);
        assert_eq!(handle.take_directive_json(), "");

        // Invalid audio args are rejected cleanly without panicking.
        assert!(!handle.push_audio(0, 48_000, 2, &[]));
        assert!(!handle.push_audio(0, 0, 2, &[0, 0, 0, 0]));
        assert!(!handle.push_audio(0, 48_000, 3, &[0, 0, 0, 0, 0, 0]));
        assert!(!handle.push_audio(0, 48_000, 2, &[0, 0, 0]));
        assert!(handle.push_audio(100, 48_000, 2, &[1, 2, 3, 4]));
    }

    #[tokio::test]
    async fn run_mirror_host_emits_stop_directive_on_error_and_normal_exit() {
        let dir =
            std::env::temp_dir().join(format!("tetherly-mirror-exit-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let client = crate::client::AndroidClient::load_or_create(&dir, "MirrorUnit").unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        let session = client.start(addr, None, true);
        let peer_id = tetherly_core::DeviceId::from_id_pk(&[7u8; 32]);

        // 1) Error exit (control session not connected) must set stop: true before MIRROR_ERROR.
        let (audio_tx_err, audio_rx_err) = mpsc::channel(AUDIO_OUTBOUND_CAP);
        let shared_err = Arc::new(MirrorShared {
            state: AtomicI32::new(MIRROR_CONNECTING),
            last_error: Mutex::new(None),
            outbound_slot: Mutex::new(VecDeque::new()),
            outbound_notify: tokio::sync::Notify::new(),
            audio_seq: AtomicU64::new(0),
            audio_tx: audio_tx_err,
            directive: Mutex::new(EncoderDirective::default()),
            inputs: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(false),
            stop_notify: tokio::sync::Notify::new(),
        });
        run_mirror_host(
            session.clone(),
            shared_err.clone(),
            peer_id.clone(),
            "mirror-unit-err".into(),
            MirrorHostConfig {
                width: 1080,
                height: 2400,
                allow_control: false,
                pull_session_id: Some("pull-unit-1".into()),
            },
            true,
            audio_rx_err,
        )
        .await;
        let handle_err = MirrorHostHandle { shared: shared_err };
        assert_eq!(handle_err.state_code(), MIRROR_ERROR);
        let json_err = handle_err.take_directive_json();
        let val_err: serde_json::Value = serde_json::from_str(&json_err).unwrap();
        assert_eq!(val_err["stop"], true);

        // 2) Normal stop exit also emits stop: true before MIRROR_IDLE.
        let (audio_tx_ok, audio_rx_ok) = mpsc::channel(AUDIO_OUTBOUND_CAP);
        let shared_ok = Arc::new(MirrorShared {
            state: AtomicI32::new(MIRROR_CONNECTING),
            last_error: Mutex::new(None),
            outbound_slot: Mutex::new(VecDeque::new()),
            outbound_notify: tokio::sync::Notify::new(),
            audio_seq: AtomicU64::new(0),
            audio_tx: audio_tx_ok,
            directive: Mutex::new(EncoderDirective::default()),
            inputs: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(true),
            stop_notify: tokio::sync::Notify::new(),
        });
        run_mirror_host(
            session.clone(),
            shared_ok.clone(),
            peer_id,
            "mirror-unit-ok".into(),
            MirrorHostConfig {
                width: 1080,
                height: 2400,
                allow_control: false,
                pull_session_id: None,
            },
            false,
            audio_rx_ok,
        )
        .await;
        let handle_ok = MirrorHostHandle { shared: shared_ok };
        assert_eq!(handle_ok.state_code(), MIRROR_IDLE);
        let json_ok = handle_ok.take_directive_json();
        let val_ok: serde_json::Value = serde_json::from_str(&json_ok).unwrap();
        assert_eq!(val_ok["stop"], true);

        session.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
