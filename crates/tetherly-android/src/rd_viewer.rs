// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Phone -> Desktop Remote Control Viewer (`45717` signaling + `45720` H.264 screen + `45719` input).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tetherly_core::frame::{decode_unix_ms, ping, pong, InnerFrame, TYPE_PING};
use tetherly_core::liveness::Liveness;
use tetherly_core::ports::{Clock, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::{
    input_units_cap, ControlMsg, InputEvent, InputKind, RemoteSessionCloseFrame,
    RemoteSessionDirection, RemoteSessionReason, RemoteSessionRequestFrame, ScreenAssembler,
    ScreenAudioFrame, ScreenDisplaysFrame, ScreenFecAssembler, ScreenFecShard, ScreenFrame,
    TcpLimiter, INPUT_UNICODE_CAP, SCREEN_AUDIO_CAP, SCREEN_COMPRESS_H264, SCREEN_UNITS,
    TYPE_SCREEN_AUDIO, TYPE_SCREEN_DISPLAYS, TYPE_SCREEN_FEC, TYPE_SCREEN_FRAME,
};
use tetherly_net::relay::RelayChannel;
use tetherly_net::session::{dial_session, ActiveSession, SessionConfig, HANDSHAKE_TIMEOUT};
use tokio::sync::mpsc;
use tracing::warn;

use crate::client::SessionHandle;

pub const RD_IDLE: i32 = 0;
pub const RD_CONNECTING: i32 = 1;
pub const RD_STREAMING: i32 = 2;
pub const RD_CONTROLLING: i32 = 3;
pub const RD_ERROR: i32 = 4;

const H264_FIFO_CAP: usize = 30;
const AUDIO_FIFO_CAP: usize = 32;
const SIGNAL_TIMEOUT: Duration = Duration::from_secs(6);
const CHANNEL_DIAL_TIMEOUT: Duration = Duration::from_secs(6);
const TEARDOWN_SEND_TIMEOUT: Duration = Duration::from_millis(300);
const CTL_QUEUE_CAP: usize = 64;
const INPUT_QUEUE_SOFT_CAP: usize = 512;
const INPUT_QUEUE_HARD_CAP: usize = 1024;
const TEXT_SEND_MAX_CHARS: usize = 1024;
const SUBCHANNEL_PING_INTERVAL: Duration = Duration::from_secs(5);
const SUBCHANNEL_LIVENESS_DEADLINE: Duration = Duration::from_secs(15);

static RD_AUDIO_ENABLED: AtomicBool = AtomicBool::new(true);

/// Toggle whether remote-desktop viewer advertises `SCREEN_AUDIO_CAP` on new sessions.
pub fn set_audio_enabled(enabled: bool) {
    RD_AUDIO_ENABLED.store(enabled, Ordering::Release);
}

/// Return whether remote-desktop audio streaming capability is currently enabled.
pub fn is_audio_enabled() -> bool {
    RD_AUDIO_ENABLED.load(Ordering::Acquire)
}

static NEXT_RD_SID: AtomicU64 = AtomicU64::new(1);
static NEXT_H264_GEN: AtomicU64 = AtomicU64::new(0);
static NEXT_AUDIO_GEN: AtomicU64 = AtomicU64::new(0);

fn next_monotonic_gen(counter: &AtomicU64, queue_next_gen: &mut u64) -> u64 {
    let mut prev = counter.load(Ordering::Acquire);
    loop {
        let base = prev.max(*queue_next_gen);
        let next = base.saturating_add(1);
        match counter.compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                *queue_next_gen = next;
                return next;
            }
            Err(actual) => prev = actual,
        }
    }
}

#[derive(Clone)]
struct H264Unit {
    gen: u64,
    seq: u64,
    width: u32,
    height: u32,
    is_idr: bool,
    discontinuity: bool,
    data: Vec<u8>,
}

struct H264Queue {
    frames: VecDeque<H264Unit>,
    next_gen: u64,
    discontinuity: bool,
}

impl Default for H264Queue {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            next_gen: NEXT_H264_GEN.load(Ordering::Acquire),
            discontinuity: false,
        }
    }
}

#[derive(Clone)]
struct AudioUnit {
    gen: u64,
    sample_rate: u32,
    channels: u8,
    pcm: Vec<u8>,
}

struct AudioQueue {
    chunks: VecDeque<AudioUnit>,
    next_gen: u64,
}

impl Default for AudioQueue {
    fn default() -> Self {
        Self {
            chunks: VecDeque::new(),
            next_gen: NEXT_AUDIO_GEN.load(Ordering::Acquire),
        }
    }
}

struct ViewerShared {
    state: AtomicI32,
    last_error: Mutex<Option<String>>,
    screen_size: Mutex<(u32, u32)>,
    displays: Mutex<Option<ScreenDisplaysFrame>>,
    h264: Mutex<H264Queue>,
    h264_cv: Condvar,
    audio: Mutex<AudioQueue>,
    audio_cv: Condvar,
    ctl_tx: mpsc::Sender<ControlMsg>,
    input_queue: Mutex<VecDeque<InputKind>>,
    input_notify: tokio::sync::Notify,
    stop: AtomicBool,
    stop_notify: tokio::sync::Notify,
}

#[derive(Clone)]
pub struct RemoteViewerHandle {
    shared: Arc<ViewerShared>,
}

impl RemoteViewerHandle {
    pub fn start(session: &SessionHandle, preset: String) -> Result<RemoteViewerHandle, String> {
        if session.active_route().is_none() {
            return Err("no active control session".to_string());
        }
        let peer_id = session
            .connected_peer()
            .ok_or_else(|| "peer not connected".to_string())?;
        let preset_name = if preset.trim().is_empty() {
            "auto".to_string()
        } else {
            preset.trim().to_ascii_lowercase()
        };
        let initial_encoder = preset_to_control_msg(&preset_name)?;

        let seq_n = NEXT_RD_SID.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("rd-{}-{seq_n}", SystemClock.unix_ms());
        let (ctl_tx, ctl_rx) = mpsc::channel::<ControlMsg>(CTL_QUEUE_CAP);

        let shared = Arc::new(ViewerShared {
            state: AtomicI32::new(RD_CONNECTING),
            last_error: Mutex::new(None),
            screen_size: Mutex::new((0, 0)),
            displays: Mutex::new(None),
            h264: Mutex::new(H264Queue::default()),
            h264_cv: Condvar::new(),
            audio: Mutex::new(AudioQueue::default()),
            audio_cv: Condvar::new(),
            ctl_tx,
            input_queue: Mutex::new(VecDeque::new()),
            input_notify: tokio::sync::Notify::new(),
            stop: AtomicBool::new(false),
            stop_notify: tokio::sync::Notify::new(),
        });

        let handle = RemoteViewerHandle {
            shared: shared.clone(),
        };
        let sess_handle = session.clone();
        session.runtime().spawn(async move {
            run_viewer(
                sess_handle,
                shared,
                peer_id,
                session_id,
                initial_encoder,
                ctl_rx,
            )
            .await;
        });
        Ok(handle)
    }

    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.stop_notify.notify_waiters();
        self.shared.input_notify.notify_waiters();
        notify_media_waiters(&self.shared);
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

    pub fn screen_size(&self) -> (u32, u32) {
        *self
            .shared
            .screen_size
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Return JSON matching Frozen Contract #1:
    /// `{"active_display_id":u8,"displays":[{"id":u8,"name":String,"width":u32,"height":u32,"scale_pct":u32,"is_primary":bool,"is_virtual":bool}]}`
    /// or `""` before any display list has been received.
    pub fn displays_json(&self) -> String {
        let guard = self
            .shared
            .displays
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(ref frame) = *guard else {
            return String::new();
        };
        let displays: Vec<serde_json::Value> = frame
            .displays
            .iter()
            .map(|d| {
                serde_json::json!({
                    "id": d.display_id,
                    "name": d.title,
                    "width": d.width,
                    "height": d.height,
                    "scale_pct": d.scale_factor_pct,
                    "is_primary": d.is_primary,
                    "is_virtual": d.is_virtual,
                })
            })
            .collect();
        serde_json::json!({
            "active_display_id": frame.active_display_id,
            "displays": displays,
        })
        .to_string()
    }

    /// Block up to `timeout` for the next H.264 Annex-B access unit with `gen > after_gen`.
    /// Returns empty `Vec` on timeout/stop, or 28-byte LE header
    /// `[gen:u64][seq:u64][w:u32][h:u32][flags:u32]` + Annex-B payload.
    /// `flags`: bit0 = is_idr (1), bit1 = is_h264 (2), bit2 = discontinuity (4).
    pub fn poll_h264_packed(&self, after_gen: u64, timeout: Duration) -> Vec<u8> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.shared.h264.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            while let Some(front) = guard.frames.front() {
                if front.gen <= after_gen {
                    guard.frames.pop_front();
                } else {
                    break;
                }
            }
            if let Some(unit) = guard.frames.pop_front() {
                return pack_h264_unit(&unit);
            }
            let state = self.shared.state.load(Ordering::Acquire);
            if self.shared.stop.load(Ordering::Acquire) || state == RD_ERROR || state == RD_IDLE {
                return Vec::new();
            }
            let now = Instant::now();
            if now >= deadline {
                return Vec::new();
            }
            let (next_guard, wait_res) = self
                .shared
                .h264_cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if wait_res.timed_out() && guard.frames.is_empty() {
                return Vec::new();
            }
        }
    }

    /// Block up to `timeout_ms` for the next decoded PCM audio chunk with `gen > after_gen`.
    /// Returns `None` on timeout/stop, or `[gen:u64 LE][sample_rate:u32 LE][channels:u8][pcm...]`.
    pub fn poll_audio(&self, after_gen: u64, timeout_ms: u64) -> Option<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut guard = self.shared.audio.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            while let Some(front) = guard.chunks.front() {
                if front.gen <= after_gen {
                    guard.chunks.pop_front();
                } else {
                    break;
                }
            }
            if let Some(unit) = guard.chunks.pop_front() {
                return Some(pack_audio_unit(&unit));
            }
            let state = self.shared.state.load(Ordering::Acquire);
            if self.shared.stop.load(Ordering::Acquire) || state == RD_ERROR || state == RD_IDLE {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (next_guard, wait_res) = self
                .shared
                .audio_cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if wait_res.timed_out() && guard.chunks.is_empty() {
                return None;
            }
        }
    }

    pub fn switch_display(&self, id: u8) {
        let _ = self
            .shared
            .ctl_tx
            .try_send(ControlMsg::SwitchDisplay { display_id: id });
    }

    pub fn set_preset(&self, preset: &str) {
        if let Ok(msg) = preset_to_control_msg(preset) {
            let _ = self.shared.ctl_tx.try_send(msg);
        }
    }

    pub fn request_keyframe(&self) {
        let _ = self.shared.ctl_tx.try_send(ControlMsg::KeyframeRequest);
    }

    pub fn send_move(&self, x: i32, y: i32) {
        if self.shared.state.load(Ordering::Acquire) != RD_CONTROLLING {
            return;
        }
        let kind = InputKind::Move {
            x: x.clamp(0, SCREEN_UNITS),
            y: y.clamp(0, SCREEN_UNITS),
        };
        let mut notified = false;
        {
            let mut q = self
                .shared
                .input_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(InputKind::Move { .. }) = q.back() {
                *q.back_mut().expect("non-empty") = kind;
                notified = true;
            } else {
                if q.len() >= INPUT_QUEUE_SOFT_CAP {
                    if let Some(pos) = q.iter().position(|k| matches!(k, InputKind::Move { .. })) {
                        q.remove(pos);
                    }
                }
                if q.len() < INPUT_QUEUE_HARD_CAP {
                    q.push_back(kind);
                    notified = true;
                }
            }
        }
        if notified {
            self.shared.input_notify.notify_one();
        }
    }

    pub fn send_button(&self, mask: u8, down: bool) {
        self.push_non_coalesced_input(InputKind::Button { mask, down });
    }

    pub fn send_wheel(&self, dx: i16, dy: i16) {
        self.push_non_coalesced_input(InputKind::Wheel { dx, dy });
    }

    pub fn send_key(&self, code: u16, down: bool, mods: u8) {
        self.push_non_coalesced_input(InputKind::Key { code, down, mods });
    }

    /// Queue Unicode codepoints for text input. Never logs `text`.
    pub fn send_text(&self, text: &str) {
        if text.is_empty() || self.shared.state.load(Ordering::Acquire) != RD_CONTROLLING {
            return;
        }
        let normalized = text.replace("\r\n", "\n");
        let mut pushed = false;
        {
            let mut q = self
                .shared
                .input_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for ch in normalized
                .chars()
                .filter(|&c| c != '\0')
                .take(TEXT_SEND_MAX_CHARS)
            {
                if q.len() >= INPUT_QUEUE_HARD_CAP {
                    break;
                }
                q.push_back(InputKind::Unicode {
                    codepoint: ch as u32,
                });
                pushed = true;
            }
        }
        if pushed {
            self.shared.input_notify.notify_one();
        }
    }

    fn push_non_coalesced_input(&self, kind: InputKind) {
        if self.shared.state.load(Ordering::Acquire) != RD_CONTROLLING {
            return;
        }
        let pushed = {
            let mut q = self
                .shared
                .input_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if q.len() >= INPUT_QUEUE_HARD_CAP {
                false
            } else {
                q.push_back(kind);
                true
            }
        };
        if pushed {
            self.shared.input_notify.notify_one();
        }
    }
}

fn pack_h264_unit(unit: &H264Unit) -> Vec<u8> {
    let mut flags: u32 = 2; // bit1 = is_h264
    if unit.is_idr {
        flags |= 1; // bit0 = is_idr
    } else if unit.discontinuity {
        flags |= 4; // bit2 = discontinuity
    }
    let mut out = Vec::with_capacity(28 + unit.data.len());
    out.extend_from_slice(&unit.gen.to_le_bytes());
    out.extend_from_slice(&unit.seq.to_le_bytes());
    out.extend_from_slice(&unit.width.to_le_bytes());
    out.extend_from_slice(&unit.height.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&unit.data);
    out
}

fn pack_audio_unit(unit: &AudioUnit) -> Vec<u8> {
    let mut out = Vec::with_capacity(13 + unit.pcm.len());
    out.extend_from_slice(&unit.gen.to_le_bytes());
    out.extend_from_slice(&unit.sample_rate.to_le_bytes());
    out.push(unit.channels);
    out.extend_from_slice(&unit.pcm);
    out
}

fn preset_to_control_msg(preset: &str) -> Result<ControlMsg, String> {
    let normalized = preset.trim().to_ascii_lowercase();
    let (codec, scale_pct, fps, profile, bitrate_kbps, qp_max) = match normalized.as_str() {
        "" | "auto" => (2u8, 100u8, 60u8, 2u8, 6000u16, 30u8),
        "ultra_smooth" => (2u8, 50u8, 20u8, 2u8, 600u16, 44u8),
        "smooth" => (2, 75, 30, 2, 1500, 40),
        "balanced" => (2, 100, 30, 1, 2500, 34),
        "sharp" => (2, 100, 30, 1, 4500, 26),
        // Mobile RD viewer only decodes H.264 Annex-B (`SCREEN_COMPRESS_H264`), so keep
        // `"lossless"` on high-fidelity H.264 instead of Zstd (which would drop all frames).
        "lossless" => (2, 100, 30, 1, 12_000, 14),
        other => {
            return Err(format!(
                "unknown remote preset '{other}' (expected auto|ultra_smooth|smooth|balanced|sharp|lossless)"
            ));
        }
    };
    Ok(ControlMsg::SetStreamEncoder {
        codec,
        scale_pct,
        fps,
        profile,
        bitrate_kbps,
        qp_max,
    })
}

fn h264_annex_b_is_idr(data: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 3 < data.len() {
        let start = if i + 4 <= data.len() && data[i..i + 4] == [0, 0, 0, 1] {
            i + 4
        } else if data[i..i + 3] == [0, 0, 1] {
            i + 3
        } else {
            i += 1;
            continue;
        };
        if start < data.len() {
            let nal_type = data[start] & 0x1F;
            if nal_type == 5 || nal_type == 7 {
                return true;
            }
        }
        i = start + 1;
    }
    false
}

fn notify_media_waiters(shared: &ViewerShared) {
    drop(shared.h264.lock().unwrap_or_else(|e| e.into_inner()));
    shared.h264_cv.notify_all();
    drop(shared.audio.lock().unwrap_or_else(|e| e.into_inner()));
    shared.audio_cv.notify_all();
}

fn set_viewer_error(shared: &ViewerShared, msg: impl Into<String>) {
    *shared.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.into());
    shared.state.store(RD_ERROR, Ordering::Release);
    notify_media_waiters(shared);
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
        return Err("peer identity mismatch on subchannel".to_string());
    }
    Ok(sess)
}

async fn run_viewer(
    session: SessionHandle,
    shared: Arc<ViewerShared>,
    peer_id: tetherly_core::DeviceId,
    session_id: String,
    initial_encoder: ControlMsg,
    mut ctl_rx: mpsc::Receiver<ControlMsg>,
) {
    let initial_epoch = session.subchannel_epoch();
    let drop_notify = session.subchannel_reset_notify();

    let req = RemoteSessionRequestFrame {
        session_id: session_id.clone(),
        client_device_id: session.identity().device_id().as_str().to_string(),
        reason: RemoteSessionReason::UserInitiated,
        timestamp_ms: SystemClock.unix_ms(),
        direction: Some(RemoteSessionDirection::Standard),
        allow_control: None,
        screen_width: None,
        screen_height: None,
        keymap_profile: None,
    };
    let req_frame = match req.to_frame() {
        Ok(f) => f,
        Err(e) => {
            set_viewer_error(&shared, format!("encode request: {e}"));
            return;
        }
    };
    if !session.send_control_frame(req_frame) {
        set_viewer_error(&shared, "control session not connected");
        return;
    }

    let stop_fut = shared.stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();
    if shared.stop.load(Ordering::Acquire) {
        send_close(&session, &session_id, "viewer stopped");
        shared.state.store(RD_IDLE, Ordering::Release);
        return;
    }
    let drop_fut = drop_notify.notified();
    tokio::pin!(drop_fut);
    drop_fut.as_mut().enable();
    if session.subchannel_epoch() != initial_epoch {
        set_viewer_error(&shared, "control session dropped");
        return;
    }
    let resp = tokio::select! {
        _ = &mut stop_fut => {
            send_close(&session, &session_id, "viewer stopped");
            shared.state.store(RD_IDLE, Ordering::Release);
            return;
        }
        _ = &mut drop_fut => {
            set_viewer_error(&shared, "control session dropped");
            return;
        }
        res = session.wait_remote_resp(&session_id, SIGNAL_TIMEOUT) => res,
    };
    let Some(resp) = resp else {
        set_viewer_error(&shared, "remote session request timed out");
        send_close(&session, &session_id, "request timeout");
        return;
    };
    if !resp.accepted {
        let reason = resp.reject_reason.unwrap_or_else(|| "rejected".to_string());
        set_viewer_error(&shared, format!("remote session rejected: {reason}"));
        return;
    }
    let hb_guard = session.enter_remote_session(&session_id);
    *shared.screen_size.lock().unwrap_or_else(|e| e.into_inner()) =
        (resp.screen_width, resp.screen_height);

    let ports = session.peer_ports();
    let mut screen_caps = vec![
        "screen".into(),
        "screencodecs=h264".into(),
        "screendisplays=1".into(),
    ];
    if RD_AUDIO_ENABLED.load(Ordering::Acquire) {
        screen_caps.push(SCREEN_AUDIO_CAP.into());
    }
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
        caps: Some(screen_caps),
    };

    let stop_fut = shared.stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();
    if shared.stop.load(Ordering::Acquire) {
        send_close(&session, &session_id, "viewer stopped");
        shared.state.store(RD_IDLE, Ordering::Release);
        return;
    }
    let drop_fut = drop_notify.notified();
    tokio::pin!(drop_fut);
    drop_fut.as_mut().enable();
    if session.subchannel_epoch() != initial_epoch {
        set_viewer_error(&shared, "control session dropped");
        return;
    }
    let mut screen_sess = tokio::select! {
        _ = &mut stop_fut => {
            send_close(&session, &session_id, "viewer stopped");
            shared.state.store(RD_IDLE, Ordering::Release);
            return;
        }
        _ = &mut drop_fut => {
            set_viewer_error(&shared, "control session dropped");
            return;
        }
        res = dial_subchannel(&session, RelayChannel::Screen, ports.screen_port, &screen_cfg, &peer_id) => match res {
            Ok(s) => s,
            Err(e) => {
                set_viewer_error(&shared, e);
                send_close(&session, &session_id, "screen dial failed");
                return;
            }
        }
    };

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
        ]),
    };

    // Dial input BEFORE sending ControlMsg::Start so the screen receive loop
    // starts pumping immediately without stalling frame 1 behind an input dial.
    let stop_fut = shared.stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();
    if shared.stop.load(Ordering::Acquire) {
        teardown(&session, &session_id, Some(&mut screen_sess), None, 1).await;
        shared.state.store(RD_IDLE, Ordering::Release);
        return;
    }
    let drop_fut = drop_notify.notified();
    tokio::pin!(drop_fut);
    drop_fut.as_mut().enable();
    if session.subchannel_epoch() != initial_epoch {
        set_viewer_error(&shared, "control session dropped");
        teardown(&session, &session_id, Some(&mut screen_sess), None, 1).await;
        return;
    }
    let mut input_sess = tokio::select! {
        _ = &mut stop_fut => {
            teardown(&session, &session_id, Some(&mut screen_sess), None, 1).await;
            shared.state.store(RD_IDLE, Ordering::Release);
            return;
        }
        _ = &mut drop_fut => {
            set_viewer_error(&shared, "control session dropped");
            teardown(&session, &session_id, Some(&mut screen_sess), None, 1).await;
            return;
        }
        res = dial_subchannel(&session, RelayChannel::Input, ports.input_port, &input_cfg, &peer_id) => match res {
            Ok(s) => s,
            Err(e) => {
                set_viewer_error(&shared, e);
                teardown(&session, &session_id, Some(&mut screen_sess), None, 1).await;
                return;
            }
        }
    };

    if let Ok(f) = initial_encoder.to_frame() {
        let _ = screen_sess.send_bounded(f).await;
    }
    if let Ok(f) = ControlMsg::Start.to_frame() {
        if let Err(e) = screen_sess.send_bounded(f).await {
            set_viewer_error(&shared, format!("screen start failed: {e}"));
            teardown(
                &session,
                &session_id,
                Some(&mut screen_sess),
                Some(&mut input_sess),
                1,
            )
            .await;
            return;
        }
    }
    shared.state.store(RD_STREAMING, Ordering::Release);

    if let Ok(f) = InputEvent::enter(1).to_frame() {
        let _ = input_sess.send_bounded(f).await;
    }
    if let Ok(f) = InputEvent::move_to(2, 5000, 5000).to_frame() {
        let _ = input_sess.send_bounded(f).await;
    }
    let mut next_input_seq: u64 = 3;
    shared.state.store(RD_CONTROLLING, Ordering::Release);

    let mut assembler = ScreenAssembler::new();
    let mut fec_assembler = ScreenFecAssembler::new();
    let mut last_seq: u64 = 0;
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
    let mut fatal_err: Option<String> = None;

    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        // Flush pending input events before waiting in select!.
        loop {
            let kind_opt = {
                let mut q = shared.input_queue.lock().unwrap_or_else(|e| e.into_inner());
                q.pop_front()
            };
            let Some(kind) = kind_opt else {
                break;
            };
            let ev = InputEvent {
                seq: next_input_seq,
                kind,
            };
            next_input_seq = next_input_seq.saturating_add(1);
            if let Ok(frame) = ev.to_frame() {
                if let Err(e) = input_sess.send_bounded(frame).await {
                    fatal_err = Some(format!("input send failed: {e}"));
                    break;
                }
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
        if session.take_remote_close(&session_id) {
            break;
        }

        let inp_fut = shared.input_notify.notified();
        tokio::pin!(inp_fut);
        inp_fut.as_mut().enable();
        if !shared
            .input_queue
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
                if session.take_remote_close(&session_id) {
                    break;
                }
            }
            _ = &mut inp_fut => {
                // Loop back to drain input_queue.
            }
            ctl = ctl_rx.recv() => {
                if let Some(msg) = ctl {
                    if let Ok(frame) = msg.to_frame() {
                        if let Err(e) = screen_sess.send_bounded(frame).await {
                            fatal_err = Some(format!("screen control send failed: {e}"));
                            break;
                        }
                    }
                }
            }
            scr = screen_sess.recv_inner() => {
                match scr {
                    Ok(frame) => {
                        screen_liveness.on_inbound(clock.monotonic_ms());
                        if let Err(e) = handle_screen_frame(
                            &shared,
                            &mut screen_sess,
                            &mut assembler,
                            &mut fec_assembler,
                            &mut last_seq,
                            frame,
                        )
                        .await
                        {
                            fatal_err = Some(e);
                            break;
                        }
                    }
                    Err(e) => {
                        fatal_err = Some(format!("screen channel closed: {e}"));
                        break;
                    }
                }
            }
            inp_rx = input_sess.recv_inner() => {
                match inp_rx {
                    Ok(frame) => {
                        input_liveness.on_inbound(clock.monotonic_ms());
                        if frame.ty == TYPE_PING {
                            let ts = decode_unix_ms(&frame.payload).unwrap_or(0);
                            if let Err(e) = input_sess.send_bounded(pong(ts)).await {
                                fatal_err = Some(format!("input pong failed: {e}"));
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        fatal_err = Some(format!("input channel closed: {e}"));
                        break;
                    }
                }
            }
            _ = liveness_tick.tick() => {
                let now_mono = clock.monotonic_ms();
                if screen_liveness.is_expired(now_mono) {
                    fatal_err = Some("screen channel liveness timed out".to_string());
                    break;
                }
                if input_liveness.is_expired(now_mono) {
                    fatal_err = Some("input channel liveness timed out".to_string());
                    break;
                }
                let ts = clock.unix_ms();
                if let Err(e) = screen_sess.send_bounded(ping(ts)).await {
                    fatal_err = Some(format!("screen ping failed: {e}"));
                    break;
                }
                if let Err(e) = input_sess.send_bounded(ping(ts)).await {
                    fatal_err = Some(format!("input ping failed: {e}"));
                    break;
                }
            }
        }
    }

    drop(hb_guard);
    teardown(
        &session,
        &session_id,
        Some(&mut screen_sess),
        Some(&mut input_sess),
        next_input_seq,
    )
    .await;

    if let Some(err) = fatal_err {
        if !shared.stop.load(Ordering::Acquire) {
            set_viewer_error(&shared, err);
            return;
        }
    }
    shared.state.store(RD_IDLE, Ordering::Release);
    notify_media_waiters(&shared);
}

fn push_h264_unit(
    shared: &ViewerShared,
    seq: u64,
    width: u32,
    height: u32,
    gap: bool,
    data: Vec<u8>,
) -> bool {
    if width > 0 && height > 0 {
        let mut sz = shared.screen_size.lock().unwrap_or_else(|e| e.into_inner());
        if *sz != (width, height) {
            *sz = (width, height);
        }
    }
    let is_idr = h264_annex_b_is_idr(&data);
    let mut overflow_keyframe = false;
    {
        let mut q = shared.h264.lock().unwrap_or_else(|e| e.into_inner());
        if q.frames.len() >= H264_FIFO_CAP {
            q.frames.retain(|f| f.is_idr);
            if q.frames.len() >= H264_FIFO_CAP {
                q.frames.pop_front();
            }
            q.discontinuity = true;
            overflow_keyframe = true;
        }
        if gap && !is_idr {
            q.discontinuity = true;
        }
        if is_idr {
            q.discontinuity = false;
        }
        let gen = next_monotonic_gen(&NEXT_H264_GEN, &mut q.next_gen);
        let discont = q.discontinuity;
        q.frames.push_back(H264Unit {
            gen,
            seq,
            width,
            height,
            is_idr,
            discontinuity: discont,
            data,
        });
    }
    shared.h264_cv.notify_all();
    overflow_keyframe
}

fn push_audio_unit(shared: &ViewerShared, audio: ScreenAudioFrame) {
    {
        let mut q = shared.audio.lock().unwrap_or_else(|e| e.into_inner());
        if q.chunks.len() >= AUDIO_FIFO_CAP {
            q.chunks.pop_front();
        }
        let gen = next_monotonic_gen(&NEXT_AUDIO_GEN, &mut q.next_gen);
        q.chunks.push_back(AudioUnit {
            gen,
            sample_rate: audio.sample_rate,
            channels: audio.channels,
            pcm: audio.pcm,
        });
    }
    shared.audio_cv.notify_all();
}

async fn deliver_screen_frame(
    shared: &ViewerShared,
    screen_sess: &mut ActiveSession,
    last_seq: &mut u64,
    sf: ScreenFrame,
) -> Result<(), String> {
    if sf.seq <= *last_seq {
        return Ok(());
    }
    let prev_seq = *last_seq;
    *last_seq = sf.seq;
    let gap = prev_seq != 0 && sf.seq > prev_seq + 1;

    let mut overflow_keyframe = false;
    if sf.codec_tag == SCREEN_COMPRESS_H264 {
        overflow_keyframe = push_h264_unit(
            shared,
            sf.seq,
            sf.rect.w as u32,
            sf.rect.h as u32,
            gap,
            sf.bytes,
        );
    }
    if gap || overflow_keyframe {
        if let Ok(kf) = ControlMsg::KeyframeRequest.to_frame() {
            screen_sess
                .send_bounded(kf)
                .await
                .map_err(|e| format!("keyframe request send failed: {e}"))?;
        }
    }
    if let Ok(ack) = (ControlMsg::Ack { seq: sf.seq }).to_frame() {
        screen_sess
            .send_bounded(ack)
            .await
            .map_err(|e| format!("screen ack send failed: {e}"))?;
    }
    Ok(())
}

async fn handle_screen_frame(
    shared: &ViewerShared,
    screen_sess: &mut ActiveSession,
    assembler: &mut ScreenAssembler,
    fec_assembler: &mut ScreenFecAssembler,
    last_seq: &mut u64,
    frame: InnerFrame,
) -> Result<(), String> {
    match frame.ty {
        TYPE_PING => {
            let ts = decode_unix_ms(&frame.payload).unwrap_or(0);
            screen_sess
                .send_bounded(pong(ts))
                .await
                .map_err(|e| format!("screen pong failed: {e}"))?;
        }
        TYPE_SCREEN_DISPLAYS => match ScreenDisplaysFrame::from_frame(&frame) {
            Ok(displays) => {
                *shared.displays.lock().unwrap_or_else(|e| e.into_inner()) = Some(displays);
            }
            Err(e) => warn!(%e, "malformed screen displays frame dropped"),
        },
        TYPE_SCREEN_AUDIO => match ScreenAudioFrame::from_frame(&frame) {
            Ok(audio) => push_audio_unit(shared, audio),
            Err(e) => warn!(%e, "malformed screen audio frame dropped"),
        },
        TYPE_SCREEN_FRAME => match assembler.push(&frame) {
            Ok(Some(sf)) => deliver_screen_frame(shared, screen_sess, last_seq, sf).await?,
            Ok(None) => {}
            Err(e) => warn!(%e, "screen frame assembly error"),
        },
        TYPE_SCREEN_FEC => match ScreenFecShard::from_inner_frame(&frame) {
            Ok(shard) => match fec_assembler.push_shard(shard) {
                Ok(Some(sf)) => deliver_screen_frame(shared, screen_sess, last_seq, sf).await?,
                Ok(None) => {}
                Err(e) => warn!(%e, "screen fec assembly error"),
            },
            Err(e) => warn!(%e, "malformed screen fec shard dropped"),
        },
        _ => {}
    }
    Ok(())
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

async fn teardown(
    session: &SessionHandle,
    session_id: &str,
    screen_sess: Option<&mut ActiveSession>,
    input_sess: Option<&mut ActiveSession>,
    leave_seq: u64,
) {
    if let Some(scr) = screen_sess {
        if let Ok(f) = ControlMsg::Stop.to_frame() {
            let _ = tokio::time::timeout(TEARDOWN_SEND_TIMEOUT, scr.send_bounded(f)).await;
        }
    }
    if let Some(inp) = input_sess {
        if let Ok(f) = InputEvent::leave(leave_seq).to_frame() {
            let _ = tokio::time::timeout(TEARDOWN_SEND_TIMEOUT, inp.send_bounded(f)).await;
        }
    }
    send_close(session, session_id, "viewer stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_viewer(initial_state: i32) -> RemoteViewerHandle {
        let (ctl_tx, _ctl_rx) = mpsc::channel(1);
        RemoteViewerHandle {
            shared: Arc::new(ViewerShared {
                state: AtomicI32::new(initial_state),
                last_error: Mutex::new(None),
                screen_size: Mutex::new((0, 0)),
                displays: Mutex::new(None),
                h264: Mutex::new(H264Queue::default()),
                h264_cv: Condvar::new(),
                audio: Mutex::new(AudioQueue::default()),
                audio_cv: Condvar::new(),
                ctl_tx,
                input_queue: Mutex::new(VecDeque::new()),
                input_notify: tokio::sync::Notify::new(),
                stop: AtomicBool::new(false),
                stop_notify: tokio::sync::Notify::new(),
            }),
        }
    }

    #[test]
    fn poll_exits_promptly_when_already_in_error_or_idle() {
        for state in [RD_ERROR, RD_IDLE] {
            let viewer = make_test_viewer(state);
            let t0 = Instant::now();
            assert!(viewer
                .poll_h264_packed(0, Duration::from_secs(5))
                .is_empty());
            assert!(viewer.poll_audio(0, 5_000).is_none());
            assert!(
                t0.elapsed() < Duration::from_secs(1),
                "poll in state {state} slept instead of returning immediately"
            );
        }
    }

    #[test]
    fn set_viewer_error_wakes_blocked_h264_and_audio_pollers() {
        let viewer = make_test_viewer(RD_STREAMING);
        let t0 = Instant::now();
        std::thread::scope(|s| {
            let h264_t = s.spawn(|| viewer.poll_h264_packed(0, Duration::from_secs(5)));
            let audio_t = s.spawn(|| viewer.poll_audio(0, 5_000));
            std::thread::sleep(Duration::from_millis(20));
            set_viewer_error(&viewer.shared, "screen channel failed");
            assert!(h264_t.join().unwrap().is_empty());
            assert!(audio_t.join().unwrap().is_none());
        });
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert_eq!(viewer.state_code(), RD_ERROR);
    }

    #[test]
    fn stop_and_error_never_lose_condvar_wakeups_under_concurrency() {
        for _ in 0..30 {
            let viewer_stop = make_test_viewer(RD_CONTROLLING);
            let t0 = Instant::now();
            std::thread::scope(|s| {
                let h264_t = s.spawn(|| viewer_stop.poll_h264_packed(0, Duration::from_secs(5)));
                let audio_t = s.spawn(|| viewer_stop.poll_audio(0, 5_000));
                viewer_stop.stop();
                assert!(h264_t.join().unwrap().is_empty());
                assert!(audio_t.join().unwrap().is_none());
            });
            assert!(t0.elapsed() < Duration::from_secs(1));

            let viewer_err = make_test_viewer(RD_CONTROLLING);
            let t1 = Instant::now();
            std::thread::scope(|s| {
                let h264_t = s.spawn(|| viewer_err.poll_h264_packed(0, Duration::from_secs(5)));
                let audio_t = s.spawn(|| viewer_err.poll_audio(0, 5_000));
                set_viewer_error(&viewer_err.shared, "fatal");
                assert!(h264_t.join().unwrap().is_empty());
                assert!(audio_t.join().unwrap().is_none());
            });
            assert!(t1.elapsed() < Duration::from_secs(1));
        }
    }

    #[test]
    fn all_accepted_presets_emit_h264_within_bounds() {
        for preset in [
            "",
            "auto",
            "AUTO",
            " ultra_smooth ",
            "smooth",
            "balanced",
            "sharp",
            "lossless",
            "LOSSLESS",
        ] {
            let msg = preset_to_control_msg(preset).unwrap_or_else(|e| {
                panic!("preset '{preset}' should succeed: {e}");
            });
            match msg {
                ControlMsg::SetStreamEncoder {
                    codec,
                    scale_pct,
                    fps,
                    profile,
                    bitrate_kbps,
                    qp_max,
                } => {
                    assert_eq!(codec, 2, "preset '{preset}' must emit H.264 codec==2");
                    assert!(
                        (25..=100).contains(&scale_pct),
                        "preset '{preset}' scale_pct={scale_pct}"
                    );
                    assert!((5..=60).contains(&fps), "preset '{preset}' fps={fps}");
                    assert!(
                        (1..=2).contains(&profile),
                        "preset '{preset}' profile={profile}"
                    );
                    assert!(
                        (200..=20_000).contains(&bitrate_kbps),
                        "preset '{preset}' bitrate_kbps={bitrate_kbps}"
                    );
                    assert!(
                        (10..=51).contains(&qp_max),
                        "preset '{preset}' qp_max={qp_max}"
                    );
                }
                other => panic!("unexpected ControlMsg for '{preset}': {other:?}"),
            }
        }
        assert!(preset_to_control_msg("zstd").is_err());
    }

    #[test]
    fn h264_and_audio_generations_are_monotonic_across_restarts() {
        use tetherly_core::AUDIO_CODEC_PCM_S16LE;

        let idr = vec![0u8, 0, 0, 1, 0x65, 0x88, 0x84];
        let v1 = make_test_viewer(RD_CONTROLLING);
        let mut last_h264_gen = 0u64;
        for seq in 1..=20u64 {
            assert!(!push_h264_unit(
                &v1.shared,
                seq,
                1280,
                720,
                false,
                idr.clone()
            ));
            let pkt = v1.poll_h264_packed(last_h264_gen, Duration::from_millis(50));
            assert!(pkt.len() > 28);
            let gen = u64::from_le_bytes(pkt[0..8].try_into().unwrap());
            assert!(gen > last_h264_gen);
            last_h264_gen = gen;
        }

        let mut last_audio_gen = 0u64;
        for seq in 1..=15u64 {
            push_audio_unit(
                &v1.shared,
                ScreenAudioFrame {
                    seq,
                    pts_us: seq * 20_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AUDIO_CODEC_PCM_S16LE,
                    pcm: vec![1, 2, 3, 4],
                },
            );
            let pkt = v1.poll_audio(last_audio_gen, 50).expect("audio chunk");
            let gen = u64::from_le_bytes(pkt[0..8].try_into().unwrap());
            assert!(gen > last_audio_gen);
            last_audio_gen = gen;
        }
        v1.stop();

        // Simulate restart: new viewer initializes queues from process-wide monotonic counters.
        let v2 = make_test_viewer(RD_CONTROLLING);
        assert!(
            v2.shared.h264.lock().unwrap().next_gen >= last_h264_gen,
            "new viewer h264 next_gen must not reset behind previous session"
        );
        assert!(
            v2.shared.audio.lock().unwrap().next_gen >= last_audio_gen,
            "new viewer audio next_gen must not reset behind previous session"
        );

        assert!(!push_h264_unit(&v2.shared, 1, 1280, 720, false, idr));
        let pkt2 = v2.poll_h264_packed(last_h264_gen, Duration::from_millis(50));
        assert!(
            pkt2.len() > 28,
            "first H.264 frame after restart must not be dropped by last_h264_gen={last_h264_gen}"
        );
        let gen2 = u64::from_le_bytes(pkt2[0..8].try_into().unwrap());
        assert!(gen2 > last_h264_gen);

        push_audio_unit(
            &v2.shared,
            ScreenAudioFrame {
                seq: 1,
                pts_us: 20_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AUDIO_CODEC_PCM_S16LE,
                pcm: vec![5, 6, 7, 8],
            },
        );
        let audio2 = v2
            .poll_audio(last_audio_gen, 50)
            .expect("first audio chunk after restart must not be dropped");
        let audio_gen2 = u64::from_le_bytes(audio2[0..8].try_into().unwrap());
        assert!(audio_gen2 > last_audio_gen);
        v2.stop();
    }

    #[test]
    fn inputs_are_dropped_unless_controlling_and_queue_capped_at_1024() {
        for blocked_state in [RD_IDLE, RD_CONNECTING, RD_STREAMING, RD_ERROR] {
            let v = make_test_viewer(blocked_state);
            v.send_move(100, 200);
            v.send_button(1, true);
            v.send_wheel(0, -10);
            v.send_key(0x41, true, 0);
            v.send_text("hello");
            assert!(
                v.shared.input_queue.lock().unwrap().is_empty(),
                "inputs must be dropped in state {blocked_state}"
            );
        }

        let ctrl = make_test_viewer(RD_CONTROLLING);
        // Fill 1000 Unicode chars first, then exceed hard cap 1024 with text & non-coalesced inputs.
        ctrl.send_text(&"a".repeat(1000));
        ctrl.send_text(&"b".repeat(100));
        assert_eq!(ctrl.shared.input_queue.lock().unwrap().len(), 1024);
        ctrl.send_button(1, true);
        ctrl.send_key(0x41, true, 0);
        ctrl.send_wheel(0, 1);
        assert_eq!(ctrl.shared.input_queue.lock().unwrap().len(), 1024);
    }

    #[test]
    fn audio_toggle_updates_flag_cleanly() {
        set_audio_enabled(false);
        assert!(!is_audio_enabled());
        set_audio_enabled(true);
        assert!(is_audio_enabled());
    }
}
