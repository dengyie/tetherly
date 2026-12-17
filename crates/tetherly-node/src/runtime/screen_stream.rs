// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Screen capture streaming: session setup, frame send, stats.

use super::*;
use crate::events::UiEvent;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tetherly_core::frame::InnerFrame;
use tetherly_core::{
    ControlMsg, CoreError, DeviceId, MemoryScreenSink, ScreenAssembler, ScreenAudioSyncFrame,
    ScreenFecShard, ScreenFrame, ScreenNack, ScreenPlayoutAction, ScreenProbePacket,
    ScreenProfileFrame, ScreenReceiver, ScreenRecordingMeta, ScreenRecordingWriter, ScreenState,
    ScreenStats, ScreenTunerMode, ScreenTwccFeedback, ScreenTwccStats, TYPE_SCREEN_CONTROL,
    TYPE_SCREEN_FEC, TYPE_SCREEN_NACK, TYPE_SCREEN_PROBE, TYPE_SCREEN_PROFILE, TYPE_SCREEN_SYNC,
    TYPE_SCREEN_TWCC,
};
use tetherly_net::session::{accept_session, dial_session, ActiveSession, SessionIo};
use tokio::sync::mpsc;
use tracing::warn;

/// Returns `true` when an Annex-B H.264 access unit contains an IDR slice (NAL
/// type 5) or SPS (NAL type 7).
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

/// `screencodecs=` in a caps list names `h264`.
fn caps_advertise_h264(caps: &[String]) -> bool {
    caps.iter().any(|c| {
        c.strip_prefix("screencodecs=")
            .is_some_and(|v| v.split(',').any(|n| n.trim() == "h264"))
    })
}

enum ScreenAudioCaptureSlot {
    Real {
        _cap: crate::screen::audio::DesktopAudioCapture,
    },
    #[cfg(test)]
    Simulated {
        _tx: mpsc::Sender<tetherly_core::ScreenAudioFrame>,
    },
}

fn should_run_screen_audio_capture(
    supported: bool,
    peer_supports_audio: bool,
    state: ScreenState,
    enabled: bool,
    muted: bool,
) -> bool {
    supported && peer_supports_audio && state.is_streaming() && enabled && !muted
}

async fn sync_screen_audio_capture(
    node: &Node,
    peer_supports_audio: bool,
    audio_capture: &mut Option<ScreenAudioCaptureSlot>,
    audio_rx: &mut mpsc::Receiver<tetherly_core::ScreenAudioFrame>,
) {
    let st = node.shared.screen_audio();
    #[cfg(test)]
    let forced_for_test = st.force_capture_supported_for_test.load(Ordering::Acquire);
    #[cfg(test)]
    let supported = crate::screen::audio::DesktopAudioCapture::is_supported() || forced_for_test;
    #[cfg(not(test))]
    let supported = crate::screen::audio::DesktopAudioCapture::is_supported();
    let want = should_run_screen_audio_capture(
        supported,
        peer_supports_audio,
        node.screen_state(),
        st.enabled.load(Ordering::Acquire),
        st.muted.load(Ordering::Acquire),
    );
    if want && audio_capture.is_none() {
        let (cap_tx, cap_rx) = mpsc::channel::<tetherly_core::ScreenAudioFrame>(32);
        *audio_rx = cap_rx;
        #[cfg(test)]
        let slot = if forced_for_test {
            ScreenAudioCaptureSlot::Simulated { _tx: cap_tx }
        } else {
            ScreenAudioCaptureSlot::Real {
                _cap: crate::screen::audio::DesktopAudioCapture::start(cap_tx),
            }
        };
        #[cfg(not(test))]
        let slot = ScreenAudioCaptureSlot::Real {
            _cap: crate::screen::audio::DesktopAudioCapture::start(cap_tx),
        };
        *audio_capture = Some(slot);
        st.capture_active.store(true, Ordering::Release);
        st.capture_starts.fetch_add(1, Ordering::Relaxed);
    } else if !want && audio_capture.is_some() {
        let cap = audio_capture.take();
        let (_, idle_rx) = mpsc::channel::<tetherly_core::ScreenAudioFrame>(1);
        *audio_rx = idle_rx;
        st.capture_active.store(false, Ordering::Release);
        st.capture_stops.fetch_add(1, Ordering::Relaxed);
        // Dispatch blocking thread join off async loop without stalling unmute/control select!
        drop(tokio::task::spawn_blocking(move || drop(cap)));
    }
}

impl Node {
    pub fn remote_session_audio_status(&self) -> tetherly_api::RemoteSessionAudioStatus {
        let st = self.shared.screen_audio();
        let backend = st.backend.lock().expect("screen_audio_backend").clone();
        tetherly_api::RemoteSessionAudioStatus {
            enabled: st.enabled.load(Ordering::Relaxed),
            muted: st.muted.load(Ordering::Relaxed),
            available: crate::screen::audio::DesktopAudioCapture::is_supported()
                || crate::screen::audio::DesktopAudioPlayer::is_supported(),
            backend,
            frames_tx: st.frames_tx.load(Ordering::Relaxed),
            frames_rx: st.frames_rx.load(Ordering::Relaxed),
        }
    }

    pub fn patch_remote_session_audio(
        &self,
        patch: tetherly_api::RemoteSessionAudioPatch,
    ) -> tetherly_api::RemoteSessionAudioStatus {
        let st = self.shared.screen_audio();
        if let Some(enabled) = patch.enabled {
            st.enabled.store(enabled, Ordering::Release);
        }
        if let Some(muted) = patch.muted {
            st.muted.store(muted, Ordering::Release);
        }
        st.wake.notify_one();
        self.remote_session_audio_status()
    }

    pub async fn send_screen_audio_frame(
        &self,
        frame: tetherly_core::ScreenAudioFrame,
    ) -> Result<bool, CoreError> {
        let st = self.shared.screen_audio();
        if !st.enabled.load(Ordering::Relaxed) || st.muted.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let inner = frame.to_frame()?;
        let out_tx = self.shared.screen_out.lock().await.clone();
        if let Some(tx) = out_tx {
            return match tx.try_send(inner) {
                Ok(()) => {
                    st.frames_tx.fetch_add(1, Ordering::Relaxed);
                    Ok(true)
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => Ok(false),
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    Err(CoreError::ScreenRefused("screen channel closed".into()))
                }
            };
        }
        let client_tx = self.shared.screen_client_out.lock().await.clone();
        if let Some(tx) = client_tx {
            return match tx.try_send(inner) {
                Ok(()) => {
                    st.frames_tx.fetch_add(1, Ordering::Relaxed);
                    Ok(true)
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => Ok(false),
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    Err(CoreError::ScreenRefused("screen channel closed".into()))
                }
            };
        }
        Err(CoreError::ScreenRefused("no screen channel open".into()))
    }

    /// ADR-079: the outbound encoder uses H.264 only when the peer actually
    /// viewing this screen advertised it. Re-run on screen attach and on
    /// every caps merge; another peer's caps never decide it.
    pub(crate) fn refresh_screen_codec(&self) {
        let Some(sel) = &self.shared.screen_encode_codec else {
            return;
        };
        let viewer = self.shared.screen_peer.lock().expect("screen_peer").clone();
        let supports = viewer.is_some_and(|v| {
            self.shared
                .live
                .lock()
                .expect("live")
                .get(&v)
                .is_some_and(|l| caps_advertise_h264(&l.caps))
        });
        sel.set_peer_supports_h264(supports);
    }

    pub fn screen_port(&self) -> u16 {
        self.shared.bound_screen.load(Ordering::SeqCst)
    }

    pub fn screen_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.screen_port()))
    }

    pub(super) fn clear_screen_last_error(&self) {
        if let Ok(mut guard) = self.shared.screen_last_error.lock() {
            *guard = None;
        }
    }

    pub(super) fn set_screen_last_error(&self, msg: impl Into<String>) {
        if let Ok(mut guard) = self.shared.screen_last_error.lock() {
            *guard = Some(msg.into());
        }
    }

    async fn handle_inbound_screen_audio(
        node: &Node,
        frame: &InnerFrame,
        audio_player: &mut Option<crate::screen::audio::DesktopAudioPlayer>,
    ) {
        let Ok(audio) = tetherly_core::ScreenAudioFrame::from_frame(frame) else {
            return;
        };
        let audio_st = node.shared.screen_audio();
        audio_st.frames_rx.fetch_add(1, Ordering::Relaxed);
        if !audio_st.enabled.load(Ordering::Relaxed) || audio_st.muted.load(Ordering::Relaxed) {
            return;
        }
        if audio_player.is_none() {
            match tokio::task::spawn_blocking(crate::screen::audio::DesktopAudioPlayer::start).await
            {
                Ok(player) => *audio_player = Some(player),
                Err(e) => {
                    tracing::warn!(%e, "screen audio player init task failed");
                    return;
                }
            }
        }
        if let Some(player) = audio_player.as_ref() {
            player.push(audio);
        }
    }

    fn reset_receiver_tile_cache(rx: &mut Vec<Option<Vec<u8>>>, target_len: usize) {
        let target_len = target_len.min(tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES as usize);
        rx.fill(None);
        rx.truncate(target_len);
        if rx.len() < target_len {
            rx.resize(target_len, None);
        }
        rx.shrink_to(target_len);
    }

    fn insert_receiver_tile_cache(
        rx: &mut Vec<Option<Vec<u8>>>,
        cache_id: u16,
        max_entries: u16,
        data: Vec<u8>,
    ) -> bool {
        let cap = max_entries.min(tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES) as usize;
        let id = cache_id as usize;
        if id >= cap {
            return false;
        }
        if rx.len() > cap {
            rx.truncate(cap);
            rx.shrink_to(cap);
        }
        if id >= rx.len() {
            rx.resize(id + 1, None);
        }
        rx[id] = Some(data);
        true
    }

    fn apply_set_screen_tile_cache_mode(&self, enabled: bool, max_entries: u16) {
        let mut cfg = self.shared.screen_tile_cache_config.write().unwrap();
        cfg.enabled = enabled;
        cfg.max_entries = max_entries.clamp(
            tetherly_core::SCREEN_TILE_CACHE_MIN_ENTRIES,
            tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES,
        );
        self.shared
            .screen_tile_cache_dict
            .lock()
            .unwrap()
            .resize(cfg.max_entries);
        let target = cfg.max_entries as usize;
        let mut rx = self.shared.screen_tile_cache_receiver.lock().unwrap();
        if rx.len() != target {
            rx.fill(None);
        }
        rx.truncate(target);
        if rx.len() < target {
            rx.resize(target, None);
        }
        rx.shrink_to(target);
    }

    fn apply_reset_screen_tile_cache_mode(&self) {
        let mut cfg = self.shared.screen_tile_cache_config.write().unwrap();
        *cfg = tetherly_core::ScreenTileCacheConfig::default();
        let mut dict = self.shared.screen_tile_cache_dict.lock().unwrap();
        dict.resize(cfg.max_entries);
        dict.clear();
        drop(dict);
        let mut rx = self.shared.screen_tile_cache_receiver.lock().unwrap();
        Self::reset_receiver_tile_cache(
            &mut rx,
            tetherly_core::SCREEN_TILE_CACHE_DEFAULT_MAX_ENTRIES as usize,
        );
        self.shared
            .screen_tile_cache_hits
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .screen_tile_cache_misses
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .screen_tile_cache_saved_bytes
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    fn client_playout_tick_active(
        incomplete_since: Option<(u64, bool)>,
        buffered_frames: usize,
        twcc_pending: bool,
    ) -> bool {
        incomplete_since.is_some() || buffered_frames > 0 || twcc_pending
    }

    fn sync_receiver_modes(node: &Node, receiver: &mut ScreenReceiver) {
        let target_mode = *node
            .shared
            .screen_playout_mode
            .lock()
            .expect("playout mode");
        if receiver.playout_mode() != target_mode {
            receiver.set_playout_mode(target_mode);
        }
        let target_cursor_mode = *node.shared.screen_cursor_mode.lock().expect("cursor mode");
        if receiver.cursor_mode() != target_cursor_mode {
            receiver.set_cursor_mode(target_cursor_mode);
        }
        let target_harq_mode = *node.shared.screen_harq_mode.lock().expect("harq mode");
        if receiver.harq_mode() != target_harq_mode {
            receiver.set_harq_mode(target_harq_mode);
        }
        let target_twcc_mode = *node.shared.screen_twcc_mode.lock().expect("twcc mode");
        if receiver.twcc_mode() != target_twcc_mode {
            receiver.set_twcc_mode(target_twcc_mode);
        }
        let target_probe_mode = *node.shared.screen_probe_mode.lock().expect("probe mode");
        if receiver.probe_mode() != target_probe_mode {
            receiver.set_probe_mode(target_probe_mode);
        }
        let target_sync_mode = *node.shared.screen_sync_mode.lock().expect("sync mode");
        if receiver.sync_mode() != target_sync_mode {
            receiver.set_sync_mode(target_sync_mode);
        }
        let target_latency_mode = *node
            .shared
            .screen_latency_mode
            .lock()
            .expect("latency mode");
        if receiver.latency_mode() != target_latency_mode {
            receiver.set_latency_mode(target_latency_mode);
        }
        let target_tuning_mode = *node.shared.screen_tuning_mode.lock().expect("tuning mode");
        if receiver.tuning_mode() != target_tuning_mode {
            receiver.set_tuning_mode(target_tuning_mode);
            *node
                .shared
                .screen_tuning_stats
                .lock()
                .expect("tuning stats") = receiver.tuning_report();
        }
    }

    /// Open the resume-only screen channel 45720 as the **visitor**: this node
    /// dials a trusted peer to view its screen. Pairing on 45720 is refused.
    /// Frames only start flowing after the host calls `allow()` locally and the
    /// host responds to our `Start`. Real capture is Manual-required.
    pub async fn open_screen(&self, peer: &DeviceId) -> Result<(), tetherly_net::NetError> {
        self.clear_screen_last_error();
        let port = {
            let live = self.shared.live.lock().expect("live");
            let p = live
                .get(peer)
                .ok_or(tetherly_net::NetError::ScreenRequiresTrust)?;
            match p.path {
                tetherly_core::PathKind::Relay => p.screen_port.unwrap_or(0),
                _ => p.screen_port.ok_or(tetherly_net::NetError::Handshake)?,
            }
        };
        let (stream, addr) = match self
            .dial_channel_stream(peer, tetherly_net::relay::RelayChannel::Screen, port)
            .await
        {
            Ok(pair) => pair,
            Err(e) => {
                self.set_screen_last_error(format!("screen channel connect failed: {e}"));
                return Err(e);
            }
        };
        stream.configure_screen_tcp();
        let mut cfg = self.session_config_inner(true);
        cfg.pin = None;
        cfg.screen_only = true;
        cfg.caps = Some(vec![
            "screen".to_string(),
            tetherly_core::SCREEN_AUDIO_CAP.to_string(),
        ]);
        let sess = match dial_session(stream, addr, &cfg).await {
            Ok(s) => s,
            Err(e) => {
                self.shared.telemetry.record_handshake_failed();
                self.set_screen_last_error(format!("screen channel handshake failed: {e}"));
                return Err(e);
            }
        };
        if let Err(e) = self.admit_channel(&sess, Some(peer), "screen") {
            self.set_screen_last_error(format!("screen channel admit failed: {e}"));
            return Err(e);
        }
        self.attach_screen_client(sess).await;
        Ok(())
    }

    /// Accept a 45720 screen connection. The peer wants to view this machine's
    /// screen. We refuse to stream until the local user clicks `allow()`.
    pub(super) async fn accept_screen<S: SessionIo>(
        &self,
        stream: S,
        addr: SocketAddr,
    ) -> Result<(), tetherly_net::NetError> {
        stream.configure_low_latency();
        let mut cfg = self.session_config_inner(true);
        cfg.pin = None;
        cfg.screen_only = true;
        cfg.caps = Some(vec![
            "screen".to_string(),
            tetherly_core::SCREEN_AUDIO_CAP.to_string(),
        ]);
        let sess = match accept_session(stream, addr, &cfg).await {
            Ok(s) => s,
            Err(e) => {
                self.shared.telemetry.record_handshake_failed();
                return Err(e);
            }
        };
        self.admit_channel(&sess, None, "screen")?;
        if sess
            .peer_hello
            .caps
            .iter()
            .any(|c| c == tetherly_core::SCREEN_ROLE_SOURCE_CAP)
        {
            let sid = tetherly_core::parse_session_cap(&sess.peer_hello.caps)
                .ok_or(tetherly_net::NetError::ScreenRequiresTrust)?;
            if !self.validate_reverse_mirror_attach(&sess.peer_id, &sid, false) {
                tracing::warn!(
                    peer = %sess.peer_id,
                    session_id = %sid,
                    "rejected unauthorized reverse screenrole=source attach"
                );
                self.record_audit(
                    AuditCategory::Security,
                    AuditSeverity::Warning,
                    "reverse_mirror_screen_rejected",
                    Some(sess.peer_id.to_string()),
                    format!("Rejected unauthorized reverse screen attach for session {sid}"),
                    false,
                );
                return Err(tetherly_net::NetError::ScreenRequiresTrust);
            }
            self.shared
                .screen_embedded_viewer
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.mark_reverse_mirror_attached(&sid, false);
            self.attach_screen_client(sess).await;
            return Ok(());
        }
        self.attach_screen_server(sess).await;
        Ok(())
    }

    /// Immediately sever any attached host/client screen session owned by `peer_id`
    /// under `screen_registration`, advancing `screen_session_gen` so the prior
    /// task's teardown cannot overwrite a newer legitimate session.
    pub(super) async fn disconnect_screen_if_peer(&self, peer_id: &DeviceId) {
        let cleared = {
            let _registration = self.shared.screen_registration.lock().await;
            let is_target = self
                .shared
                .screen_peer
                .lock()
                .expect("screen_peer")
                .as_ref()
                == Some(peer_id);
            if !is_target {
                false
            } else {
                self.shared
                    .screen_session_gen
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                {
                    let mut engine = self.shared.screen_engine.lock().expect("screen");
                    engine.on_peer_gone();
                }
                *self.shared.screen_peer.lock().expect("screen_peer") = None;
                *self.shared.screen_out.lock().await = None;
                *self.shared.screen_ctl.lock().await = None;
                *self.shared.screen_client_out.lock().await = None;
                self.shared
                    .screen_privacy_enabled
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.shared
                    .screen_privacy_lock_input
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.shared
                    .screen_peer_recording
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.shared
                    .screen_peer_watermark_enforced
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                *self
                    .shared
                    .screen_active_display_rect
                    .lock()
                    .expect("active_display_rect") = None;
                *self
                    .shared
                    .screen_remote_displays
                    .lock()
                    .expect("remote_displays") = None;
                true
            }
        };
        if cleared {
            self.shared.screen_privacy_last_change_us.store(
                self.shared.clock.unix_us(),
                std::sync::atomic::Ordering::Relaxed,
            );
            self.reset_screen_encoder_to_cfg();
        }
    }

    /// Host side of a 45720 session: this machine is being viewed. Consent is
    /// enforced here — the peer's `Start` is refused until `screen_allow()` has
    /// run locally. Frames are pushed by the app calling `screen_send_frame()`
    /// at its own cadence (CLI loop on real hardware).
    pub(super) async fn attach_screen_server(&self, mut sess: ActiveSession) {
        let peer_id = sess.peer_id.clone();
        let peer_supports_audio = sess
            .peer_hello
            .caps
            .iter()
            .any(|c| c == tetherly_core::SCREEN_AUDIO_CAP)
            || self.peer_has_cap(&peer_id, tetherly_core::SCREEN_AUDIO_CAP);
        self.clear_screen_last_error();
        // Capacity >= 384 covers a full 16 MiB `SCREEN_PAYLOAD_MAX` frame
        // (up to 257 TMF1 fragments) plus RS FEC parity shards.
        let (tx, mut rx) = mpsc::channel::<InnerFrame>(SCREEN_QUEUE_DEPTH.max(384));
        // Claim one generation for every screen role. Registration and the
        // generation claim are serialized with teardown so an old pump cannot
        // check ownership, yield, and clear a replacement's state.
        let my_gen = {
            let _registration = self.shared.screen_registration.lock().await;
            if self.is_blocked(peer_id.as_str()) {
                tracing::warn!(
                    peer = %peer_id,
                    "screen host attach aborted: peer blocked during admission"
                );
                return;
            }
            let gen = self
                .shared
                .screen_session_gen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            self.shared
                .screen_channel_gen
                .store(gen, std::sync::atomic::Ordering::SeqCst);
            let displays = self.local_screen_displays();
            {
                let mut engine = self.shared.screen_engine.lock().expect("screen");
                if !displays.is_empty() {
                    engine.set_displays(displays);
                }
                engine.reset_in_flight();
                engine.on_peer_connected();
            }
            let audio_st = self.shared.screen_audio();
            audio_st.frames_tx.store(0, Ordering::Relaxed);
            audio_st.frames_rx.store(0, Ordering::Relaxed);
            *self.shared.screen_out.lock().await = Some(tx.clone());
            *self.shared.screen_peer.lock().expect("screen_peer") = Some(peer_id.clone());
            gen
        };
        self.shared.screen_source.force_idr();
        if let Some(sel) = &self.shared.screen_encode_codec {
            sel.force_idr();
        }
        self.refresh_screen_codec();
        {
            let codec_name = self
                .shared
                .screen_encode_codec
                .as_ref()
                .map(|c| c.active_name())
                .unwrap_or("zstd");
            let (fps, scale_pct, bitrate_kbps) = {
                let engine = self.shared.screen_engine.lock().expect("screen");
                (
                    engine.fps_target(),
                    engine.scale_pct(),
                    engine.bitrate_bps() / 1000,
                )
            };
            tracing::info!(
                peer = %peer_id,
                codec = codec_name,
                fps,
                scale_pct,
                bitrate_kbps,
                "screen host session attached"
            );
        }
        // A new screen session re-evaluates every ADR-083/084/085 bandwidth
        // tier from scratch — not just bitrate. The fps/scale/profile flags
        // gate first-frame tier selection too; leaving them set would pin a
        // second session to the previous session's adaptive tier.
        self.shared
            .screen_bitrate_applied
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .screen_fps_applied
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .screen_scale_applied
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .screen_profile_applied
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let state = self.screen_state();
        let allowed = matches!(state, ScreenState::Allowed | ScreenState::Streaming);
        self.emit(UiEvent::screen_state_changed(
            state.as_str(),
            allowed,
            Some(peer_id.to_string()),
        ));
        let mut stop = self.shared.shutdown.subscribe();
        let node = self.clone_handle();
        // Hold only a weak sender here so replacing or clearing `screen_out`
        // closes `rx` immediately instead of retaining a self-reference cycle.
        let audio_tx_slot = tx.downgrade();
        // Pipe outbound frames to the session and inbound controls into the
        // engine. The session's send/recv is the wire; the pump task below
        // produces frames on the timer.
        tokio::spawn(async move {
            let (_idle_tx, mut audio_rx) = mpsc::channel::<tetherly_core::ScreenAudioFrame>(1);
            let mut audio_capture: Option<ScreenAudioCaptureSlot> = None;
            let audio_st = node.shared.screen_audio();
            audio_st.capture_active.store(false, Ordering::Release);
            sync_screen_audio_capture(
                &node,
                peer_supports_audio,
                &mut audio_capture,
                &mut audio_rx,
            )
            .await;
            let mut audio_player: Option<crate::screen::audio::DesktopAudioPlayer> = None;
            let close_reason: &'static str;
            loop {
                tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() {
                            close_reason = "shutdown";
                            break;
                        }
                    }
                    _ = audio_st.wake.notified() => {
                        sync_screen_audio_capture(
                            &node,
                            peer_supports_audio,
                            &mut audio_capture,
                            &mut audio_rx,
                        )
                        .await;
                    }
                    audio_chunk = audio_rx.recv(), if audio_capture.is_some() => {
                        match audio_chunk {
                            Some(chunk) => {
                                let Some(audio_out_tx) = audio_tx_slot.upgrade() else {
                                    close_reason = "outbound_closed";
                                    break;
                                };
                                let streaming = node
                                    .shared
                                    .screen_engine
                                    .lock()
                                    .expect("screen")
                                    .state()
                                    .is_streaming();
                                let active = audio_st.enabled.load(Ordering::Relaxed)
                                    && !audio_st.muted.load(Ordering::Relaxed);
                                if streaming && active {
                                    if let Ok(inner) = chunk.to_frame() {
                                        if audio_out_tx.try_send(inner).is_ok() {
                                            audio_st.frames_tx.fetch_add(1, Ordering::Relaxed);
                                        }
                                    }
                                }
                            }
                            None => {
                                if let Some(cap) = audio_capture.take() {
                                    audio_st.capture_active.store(false, Ordering::Release);
                                    audio_st.capture_stops.fetch_add(1, Ordering::Relaxed);
                                    drop(tokio::task::spawn_blocking(move || drop(cap)));
                                }
                            }
                        }
                    }
                    outbound = rx.recv() => {
                        match outbound {
                            Some(frame) => {
                                let f_len = (frame.payload.len() + 12) as u64;
                                if sess.send_bounded(frame).await.is_err() {
                                    close_reason = "send_error";
                                    break;
                                }
                                node.shared.telemetry.record_screen_tx(f_len);
                            }
                            None => {
                                close_reason = "outbound_closed";
                                break;
                            }
                        }
                    }
                    inbound = sess.recv_inner() => {
                        match inbound {
                            Ok(frame) => {
                                let f_len = (frame.payload.len() + 12) as u64;
                                node.shared.telemetry.record_screen_rx(f_len);
                                if frame.ty == tetherly_core::TYPE_SCREEN_AUDIO {
                                    Node::handle_inbound_screen_audio(
                                        &node,
                                        &frame,
                                        &mut audio_player,
                                    )
                                    .await;
                                    continue;
                                }
                                if frame.ty == TYPE_SCREEN_NACK {
                                    if let Ok(nack) = ScreenNack::decode(&frame.payload) {
                                        let now_us = node.shared.clock.unix_us();
                                        let retransmit_frames = {
                                            let mut engine = node
                                                .shared
                                                .screen_engine
                                                .lock()
                                                .expect("screen");
                                            engine.handle_nack(&nack, now_us)
                                        };
                                        if nack.requires_keyframe_fallback {
                                            node.shared.screen_source.force_idr();
                                            if let Some(sel) = &node.shared.screen_encode_codec {
                                                sel.force_idr();
                                            }
                                        }
                                        for r_frame in retransmit_frames {
                                            let r_len = (r_frame.payload.len() + 12) as u64;
                                            if sess.send_bounded(r_frame).await.is_ok() {
                                                node.shared.telemetry.record_screen_tx(r_len);
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if frame.ty == tetherly_core::TYPE_SCREEN_ANNOTATION {
                                    if !matches!(
                                        node.screen_state(),
                                        ScreenState::Allowed | ScreenState::Streaming
                                    ) {
                                        warn!(peer = %peer_id, "ignoring pre-consent screen annotation frame");
                                        continue;
                                    }
                                    if let Ok(msg) = tetherly_core::ScreenAnnotationMsg::from_frame(&frame) {
                                        match msg {
                                            tetherly_core::ScreenAnnotationMsg::Add(item) => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    let _ = wb.add_item(item);
                                                    node.shared.screen_annotation_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Remove { id } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    wb.active_items_mut().retain(|it| it.id != id);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Undo { author } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    let a_opt = if author.is_empty() { None } else { Some(author.as_str()) };
                                                    let undone = wb.undo(a_opt);
                                                    if undone.is_some() {
                                                        node.shared.screen_whiteboard_undo_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                        *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                    }
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Redo { author } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    let a_opt = if author.is_empty() { None } else { Some(author.as_str()) };
                                                    let redone = wb.redo(a_opt);
                                                    if redone.is_some() {
                                                        node.shared.screen_whiteboard_redo_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                        *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                    }
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Clear => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only && wb.policy().allow_peer_clear {
                                                    wb.clear();
                                                    node.shared.screen_annotations.write().unwrap().clear();
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Snapshot(snapshot) => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    let _ = wb.import_snapshot(snapshot, true);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Policy(policy) => {
                                                warn!(peer = %peer_id, ?policy, "host ignored peer ScreenAnnotationMsg::Policy override");
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if frame.ty == TYPE_SCREEN_PROFILE {
                                    if let Ok(profile) = ScreenProfileFrame::decode(&frame.payload) {
                                        let mut engine = node
                                            .shared
                                            .screen_engine
                                            .lock()
                                            .expect("screen");
                                        engine.on_profile_frame(&profile);
                                        *node.shared.screen_latency_stats.lock().expect("latency stats") =
                                            engine.latency_report();
                                        *node.shared.screen_tuning_stats.lock().expect("tuning stats") =
                                            engine.tuning_report();
                                    }
                                    continue;
                                }
                                if frame.ty == TYPE_SCREEN_TWCC {
                                    if let Ok(feedback) = ScreenTwccFeedback::decode(&frame.payload) {
                                        let now_us = node.shared.clock.unix_us();
                                        let report = {
                                            let mut engine = node
                                                .shared
                                                .screen_engine
                                                .lock()
                                                .expect("screen");
                                            engine.handle_twcc_feedback(&feedback, now_us)
                                        };
                                        *node.shared.screen_twcc_stats.lock().expect("twcc stats") = ScreenTwccStats {
                                            mode: report.mode,
                                            feedbacks_sent: report.feedbacks_sent,
                                            feedbacks_received: report.feedbacks_received,
                                            packets_tracked: report.packets_tracked,
                                            packets_acknowledged: report.packets_acknowledged,
                                            packets_lost: report.packets_lost,
                                            loss_ratio: report.loss_ratio,
                                            delivery_rate_bps: report.delivery_rate_bps,
                                            delay_gradient_us: report.delay_gradient_us,
                                            smoothed_rtt_us: report.smoothed_rtt_us,
                                        };
                                        *node.shared.screen_probe_stats.lock().expect("probe stats") = {
                                            let engine = node.shared.screen_engine.lock().expect("screen");
                                            engine.probe_stats()
                                        };
                                        if let Some(sel) = &node.shared.screen_encode_codec {
                                            let dynamic_bitrate = {
                                                let engine = node.shared.screen_engine.lock().expect("screen");
                                                engine.bitrate_bps()
                                            };
                                            if sel.bitrate_bps() != dynamic_bitrate {
                                                sel.set_bitrate_bps(dynamic_bitrate);
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if let Ok(msg) = ControlMsg::from_frame(&frame) {
                                    if !matches!(
                                        node.screen_state(),
                                        ScreenState::Allowed | ScreenState::Streaming
                                    ) && !msg.is_pre_consent_allowed()
                                    {
                                        warn!(peer = %peer_id, ?msg, "ignoring pre-consent screen control message");
                                        continue;
                                    }
                                    let now_us = node.shared.clock.unix_us();
                                    if matches!(msg, ControlMsg::KeyframeRequest) {
                                        node.shared.screen_source.force_idr();
                                        if let Some(sel) = &node.shared.screen_encode_codec {
                                            sel.force_idr();
                                        }
                                    }
                                    if let ControlMsg::SwitchDisplay { display_id } = msg {
                                        let displays = node.local_screen_displays();
                                        if displays.is_empty() || displays.iter().any(|d| d.display_id == display_id) {
                                            let _ = node.shared.screen_source.switch_display(display_id);
                                            *node
                                                .shared
                                                .screen_active_display_rect
                                                .lock()
                                                .expect("active_display_rect") =
                                                node.shared.screen_source.active_display_rect();
                                            node.shared.screen_source.force_idr();
                                            if let Some(sel) = &node.shared.screen_encode_codec {
                                                sel.force_idr();
                                            }
                                            node.shared.screen_active_display_id.store(display_id, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_display_switches_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_last_display_switch_us.store(now_us, std::sync::atomic::Ordering::Relaxed);
                                        }
                                    }
                                    if let ControlMsg::SetPrivacyMode { enabled, lock_input } = msg {
                                        node.shared.screen_privacy_enabled.store(enabled, std::sync::atomic::Ordering::Relaxed);
                                        node.shared.screen_privacy_lock_input.store(lock_input, std::sync::atomic::Ordering::Relaxed);
                                        node.shared.screen_privacy_last_change_us.store(now_us, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    if matches!(msg, ControlMsg::Stop) {
                                        node.shared.screen_privacy_enabled.store(false, std::sync::atomic::Ordering::Relaxed);
                                        node.shared.screen_privacy_lock_input.store(false, std::sync::atomic::Ordering::Relaxed);
                                        node.shared.screen_privacy_last_change_us.store(now_us, std::sync::atomic::Ordering::Relaxed);
                                        node.shared.screen_peer_watermark_enforced.store(false, std::sync::atomic::Ordering::Relaxed);
                                        *node
                                            .shared
                                            .screen_active_display_rect
                                            .lock()
                                            .expect("active_display_rect") = None;
                                        node.reset_screen_encoder_to_cfg();
                                    }
                                    if let ControlMsg::SetWatermarkState { enabled, host_enforced } = msg {
                                        warn!(
                                            peer = %peer_id,
                                            enabled,
                                            host_enforced,
                                            "host ignored peer SetWatermarkState override"
                                        );
                                    }
                                    if matches!(msg, ControlMsg::ResetLatencyProfile) {
                                        *node.shared.screen_latency_stats.lock().expect("latency stats") = {
                                            let engine = node.shared.screen_engine.lock().expect("screen");
                                            engine.latency_report()
                                        };
                                    }
                                    if let ControlMsg::SetTuningMode { mode } = msg {
                                        let m = ScreenTunerMode::from_tag(mode);
                                        *node.shared.screen_tuning_mode.lock().expect("tuning mode") = m;
                                        if let Ok(mut engine) = node.shared.screen_engine.lock() {
                                            engine.set_tuning_mode(m);
                                            *node.shared.screen_tuning_stats.lock().expect("tuning stats") =
                                                engine.tuning_report();
                                        }
                                    }
                                    if matches!(msg, ControlMsg::ResetTuningProfile) {
                                        if let Ok(mut engine) = node.shared.screen_engine.lock() {
                                            engine.reset_tuning();
                                            *node.shared.screen_tuning_stats.lock().expect("tuning stats") =
                                                engine.tuning_report();
                                        }
                                    }
                                    if let ControlMsg::SetRecordingState { active } = msg {
                                        node.shared
                                            .screen_peer_recording
                                            .store(active, std::sync::atomic::Ordering::Relaxed);
                                        tracing::info!(active, "peer screen recording state updated");
                                    }
                                    match &msg {
                                        ControlMsg::SetLaserPointer { x, y, active, color_rgb } => {
                                            let state = if *active {
                                                Some(tetherly_core::LaserPointerState {
                                                    x: *x,
                                                    y: *y,
                                                    active: true,
                                                    color_rgb: *color_rgb,
                                                    radius: 12,
                                                })
                                            } else {
                                                None
                                            };
                                            *node.shared.screen_laser_pointer.write().unwrap() = state;
                                            node.shared.screen_laser_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::ClearAnnotations => {
                                            let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                            if !wb.policy().read_only && wb.policy().allow_peer_clear {
                                                wb.clear();
                                                node.shared.screen_annotations.write().unwrap().clear();
                                            }
                                        }
                                        ControlMsg::WhiteboardUndo { author_hash } => {
                                            let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                            if !wb.policy().read_only {
                                                let undone = if *author_hash == 0 {
                                                    wb.undo(None)
                                                } else {
                                                    let target = wb
                                                        .active_items()
                                                        .iter()
                                                        .rfind(|it| tetherly_core::hash_author(&it.author) == *author_hash)
                                                        .map(|it| it.author.clone());
                                                    wb.undo(target.as_deref())
                                                };
                                                if undone.is_some() {
                                                    node.shared.screen_whiteboard_undo_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                        }
                                        ControlMsg::WhiteboardRedo { author_hash: _ } => {
                                            let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                            if !wb.policy().read_only {
                                                let redone = wb.redo(None);
                                                if redone.is_some() {
                                                    node.shared.screen_whiteboard_redo_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                        }
                                        ControlMsg::SetWhiteboardPolicy {
                                            read_only,
                                            allow_peer_clear,
                                            max_items,
                                        } => {
                                            warn!(
                                                peer = %peer_id,
                                                read_only,
                                                allow_peer_clear,
                                                max_items,
                                                "host ignored peer SetWhiteboardPolicy override"
                                            );
                                        }
                                        ControlMsg::SetScreenRoi { x, y, w, h } => {
                                            let mut roi = node.shared.screen_roi.write().unwrap();
                                            roi.active = true;
                                            roi.x = *x;
                                            roi.y = *y;
                                            roi.w = *w;
                                            roi.h = *h;
                                            node.shared.screen_roi_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::ResetScreenRoi => {
                                            let mut roi = node.shared.screen_roi.write().unwrap();
                                            roi.active = false;
                                            roi.zoom_percent = 100;
                                            node.shared.screen_roi_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenRoiZoom { zoom_percent } => {
                                            let mut roi = node.shared.screen_roi.write().unwrap();
                                            roi.zoom_percent = *zoom_percent;
                                            node.shared.screen_roi_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenColorMode { mode, threshold } => {
                                            let mut cfg = node.shared.screen_color_mode.write().unwrap();
                                            cfg.mode = tetherly_core::ScreenColorMode::from_tag(*mode);
                                            cfg.threshold = *threshold;
                                            node.shared.screen_color_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::ResetScreenColorMode => {
                                            let mut cfg = node.shared.screen_color_mode.write().unwrap();
                                            *cfg = tetherly_core::ScreenColorConfig::default();
                                            node.shared.screen_color_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenDeltaMode { enabled, keyframe_interval } => {
                                            let mut cfg = node.shared.screen_delta_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.keyframe_interval = *keyframe_interval;
                                            node.shared.screen_delta_counter.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::ResetScreenDeltaMode => {
                                            let mut cfg = node.shared.screen_delta_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenDeltaConfig::default();
                                            node.shared.screen_delta_counter.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenQualityMetricMode { enabled, sample_interval } => {
                                            let mut cfg = node.shared.screen_quality_metric_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.sample_interval = *sample_interval;
                                            node.shared.screen_metric_counter.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::ResetScreenQualityMetricMode => {
                                            let mut cfg = node.shared.screen_quality_metric_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenQualityMetricConfig::default();
                                            node.shared.screen_metric_counter.store(0, std::sync::atomic::Ordering::Relaxed);
                                            let mut state = node.shared.screen_quality_metric_state.write().unwrap();
                                            *state = ScreenQualityMetricState::default();
                                            *node.shared.screen_metric_ref_frame.write().unwrap() = None;
                                        }
                                        ControlMsg::SetScreenQoeMode { mode, target_psnr_db, target_ssim_pct } => {
                                            let qoe_mode = tetherly_core::ScreenQoeMode::from_tag(*mode);
                                            let mut qoe = node.shared.screen_qoe_controller.write().unwrap();
                                            let cfg = tetherly_core::ScreenQoeConfig {
                                                mode: qoe_mode,
                                                target_psnr_db: *target_psnr_db,
                                                target_ssim_pct: *target_ssim_pct,
                                            };
                                            qoe.set_config(cfg);
                                            if qoe_mode.is_active() {
                                                let mut metric_cfg = node.shared.screen_quality_metric_config.write().unwrap();
                                                metric_cfg.enabled = true;
                                            }
                                        }
                                        ControlMsg::ResetScreenQoeMode => {
                                            let mut qoe = node.shared.screen_qoe_controller.write().unwrap();
                                            qoe.reset();
                                        }
                                        ControlMsg::SetScreenPirMode { mode, bands } => {
                                            let pir_mode = tetherly_core::ScreenPirMode::from_u8(*mode);
                                            let mut pir_cfg = node.shared.screen_pir_config.write().unwrap();
                                            pir_cfg.mode = pir_mode;
                                            pir_cfg.bands = *bands;
                                            if pir_mode == tetherly_core::ScreenPirMode::OnDemand {
                                                node.shared.screen_pir_active_sweep.store(true, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_pir_current_band.store(0, std::sync::atomic::Ordering::Relaxed);
                                            } else if pir_mode == tetherly_core::ScreenPirMode::Continuous {
                                                node.shared.screen_pir_active_sweep.store(true, std::sync::atomic::Ordering::Relaxed);
                                            } else {
                                                node.shared.screen_pir_active_sweep.store(false, std::sync::atomic::Ordering::Relaxed);
                                            }
                                        }
                                        ControlMsg::ResetScreenPirMode => {
                                            let mut pir_cfg = node.shared.screen_pir_config.write().unwrap();
                                            *pir_cfg = tetherly_core::ScreenPirConfig::default();
                                            node.shared.screen_pir_active_sweep.store(false, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_pir_current_band.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenLtrMode { enabled, auto_interval } => {
                                            let mut cfg = node.shared.screen_ltr_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.auto_interval = *auto_interval;
                                            if !*enabled {
                                                *node.shared.screen_sender_ltr_canvas.write().unwrap() = None;
                                                *node.shared.screen_receiver_ltr_canvas.write().unwrap() = None;
                                                node.shared.screen_ltr_current_seq.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_ltr_recovery_pending.store(false, std::sync::atomic::Ordering::Relaxed);
                                            }
                                        }
                                        ControlMsg::ResetScreenLtrMode => {
                                            let mut cfg = node.shared.screen_ltr_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenLtrConfig::default();
                                            *node.shared.screen_sender_ltr_canvas.write().unwrap() = None;
                                            *node.shared.screen_receiver_ltr_canvas.write().unwrap() = None;
                                            node.shared.screen_ltr_current_seq.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_ltr_recovery_pending.store(false, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::LtrRecoveryRequest { ltr_seq: _ } => {
                                            node.shared.screen_ltr_recoveries_requested.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_ltr_recovery_pending.store(true, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::LtrAnchorSync { ltr_seq } => {
                                            let cur_canvas = node.shared.screen_receiver_canvas.read().unwrap().clone();
                                            if let Some(canvas) = cur_canvas {
                                                *node.shared.screen_receiver_ltr_canvas.write().unwrap() = Some(canvas);
                                            }
                                            node.shared.screen_ltr_current_seq.store(*ltr_seq, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_ltr_anchors_established.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenSvcMode { mode, drop_t1 } => {
                                            let mut cfg = node.shared.screen_svc_config.write().unwrap();
                                            cfg.mode = tetherly_core::ScreenSvcMode::from_u8(*mode);
                                            cfg.drop_t1 = *drop_t1;
                                            if !cfg.is_enabled() {
                                                *node.shared.screen_sender_t0_canvas.write().unwrap() = None;
                                                *node.shared.screen_receiver_t0_canvas.write().unwrap() = None;
                                            }
                                        }
                                        ControlMsg::ResetScreenSvcMode => {
                                            let mut cfg = node.shared.screen_svc_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenSvcConfig::default();
                                            *node.shared.screen_sender_t0_canvas.write().unwrap() = None;
                                            *node.shared.screen_receiver_t0_canvas.write().unwrap() = None;
                                            node.shared.screen_svc_t0_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_svc_t1_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_svc_t1_frames_dropped.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_svc_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SvcT1DropSync { dropped_count } => {
                                            node.shared.screen_svc_t1_frames_dropped.store(*dropped_count, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenMotionMode { enabled, max_displacement } => {
                                            let mut cfg = node.shared.screen_motion_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.max_displacement = (*max_displacement).clamp(
                                                tetherly_core::SCREEN_MOTION_MIN_DISPLACEMENT,
                                                tetherly_core::SCREEN_MOTION_MAX_DISPLACEMENT,
                                            );
                                            if !*enabled {
                                                *node.shared.screen_sender_motion_canvas.write().unwrap() = None;
                                            }
                                        }
                                        ControlMsg::ResetScreenMotionMode => {
                                            let mut cfg = node.shared.screen_motion_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenMotionConfig::default();
                                            *node.shared.screen_sender_motion_canvas.write().unwrap() = None;
                                            node.shared.screen_motion_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_motion_fallback_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_motion_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::MotionScrollSync { scroll_frames_sent } => {
                                            node.shared.screen_motion_frames_sent.store(*scroll_frames_sent, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTileMode { enabled, tile_size } => {
                                            let mut cfg = node.shared.screen_tile_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.tile_size = (*tile_size).clamp(
                                                tetherly_core::SCREEN_TILE_MIN_SIZE,
                                                tetherly_core::SCREEN_TILE_MAX_SIZE,
                                            );
                                            if !*enabled {
                                                *node.shared.screen_sender_tile_canvas.write().unwrap() = None;
                                            }
                                        }
                                        ControlMsg::ResetScreenTileMode => {
                                            let mut cfg = node.shared.screen_tile_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTileConfig::default();
                                            *node.shared.screen_sender_tile_canvas.write().unwrap() = None;
                                            node.shared.screen_tile_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_dirty_tiles_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_skipped_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TileGridSync { tiles_sent } => {
                                            node.shared.screen_tile_dirty_tiles_sent.store(*tiles_sent, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTileCacheMode { enabled, max_entries } => {
                                            node.apply_set_screen_tile_cache_mode(*enabled, *max_entries);
                                        }
                                        ControlMsg::ResetScreenTileCacheMode => {
                                            node.apply_reset_screen_tile_cache_mode();
                                        }
                                        ControlMsg::TileCacheSync { hits } => {
                                            node.shared.screen_tile_cache_hits.store(*hits, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenFocusMode { enabled, mode, radius, peripheral_skip_ratio } => {
                                            let mut cfg = node.shared.screen_focus_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.mode = tetherly_core::ScreenFocusMode::from_u8(*mode);
                                            cfg.radius = (*radius).clamp(
                                                tetherly_core::SCREEN_FOCUS_MIN_RADIUS,
                                                tetherly_core::SCREEN_FOCUS_MAX_RADIUS,
                                            );
                                            cfg.peripheral_skip_ratio = (*peripheral_skip_ratio).clamp(
                                                0,
                                                tetherly_core::SCREEN_FOCUS_MAX_SKIP_RATIO,
                                            );
                                        }
                                        ControlMsg::SetScreenFocusBox { box_x, box_y, box_w, box_h } => {
                                            let mut cfg = node.shared.screen_focus_config.write().unwrap();
                                            cfg.box_x = *box_x;
                                            cfg.box_y = *box_y;
                                            cfg.box_w = *box_w;
                                            cfg.box_h = *box_h;
                                        }
                                        ControlMsg::ResetScreenFocusMode => {
                                            let mut cfg = node.shared.screen_focus_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenFocusConfig::default();
                                            node.shared.screen_focus_tiles_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_focus_peripheral_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_focus_peripheral_skipped.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_focus_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::FocusSync { focus_tiles_sent } => {
                                            node.shared.screen_focus_tiles_sent.store(*focus_tiles_sent, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::FocusPeripheralSync { peripheral_skipped } => {
                                            node.shared.screen_focus_peripheral_skipped.store(*peripheral_skipped, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTilePaletteMode { enabled, max_colors, enable_rle } => {
                                            let mut cfg = node.shared.screen_tile_palette_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.max_colors = (*max_colors).clamp(2, 16);
                                            cfg.enable_rle = *enable_rle;
                                        }
                                        ControlMsg::ResetScreenTilePaletteMode => {
                                            let mut cfg = node.shared.screen_tile_palette_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTilePaletteConfig::default();
                                            node.shared.screen_tile_palette_solid_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_palette_bilevel_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_palette_palette_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_palette_truecolor_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_palette_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TilePaletteSync { saved_bytes, .. } => {
                                            node.shared.screen_tile_palette_saved_bytes.store(*saved_bytes, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTilePredictMode { enabled, filter_mode, enable_rct } => {
                                            let mut cfg = node.shared.screen_tile_predict_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.filter_mode = tetherly_core::ScreenTilePredictFilter::from_u8(*filter_mode);
                                            cfg.enable_rct = *enable_rct;
                                        }
                                        ControlMsg::ResetScreenTilePredictMode => {
                                            let mut cfg = node.shared.screen_tile_predict_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTilePredictConfig::default();
                                            node.shared.screen_tile_predict_tiles_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_predict_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TilePredictSync { saved_bytes, .. } => {
                                            node.shared.screen_tile_predict_saved_bytes.store(*saved_bytes, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTilePresentMode { enabled, vsync_mode, double_buffer, tear_prevention } => {
                                            let mut cfg = node.shared.screen_tile_present_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.vsync_mode = tetherly_core::ScreenTilePresentVsyncMode::from_u8(*vsync_mode);
                                            cfg.double_buffer = *double_buffer;
                                            cfg.tear_prevention = *tear_prevention;
                                        }
                                        ControlMsg::ResetScreenTilePresentMode => {
                                            let mut cfg = node.shared.screen_tile_present_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTilePresentConfig::default();
                                            node.shared.screen_tile_present_committed_txs.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_present_swapped_frames.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_present_torn_prevented.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_present_total_latency_us.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TilePresentSync { committed_txs, swapped_frames } => {
                                            node.shared.screen_tile_present_committed_txs.store(*committed_txs, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_present_swapped_frames.store(*swapped_frames, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TileNackRequest { seq, tile_index, .. } => {
                                            let tile_opt = {
                                                let buf = node.shared.screen_tile_resend_buffer.read().unwrap();
                                                buf.get_tile(*seq, *tile_index)
                                            };
                                            if let Some(tile) = tile_opt {
                                                let w = tile.w.max(64);
                                                let h = tile.h.max(64);
                                                let resent_frame = tetherly_core::ScreenFrame::encode_tile_grid(
                                                    *seq as u64,
                                                    tetherly_core::ScreenRect::new(tile.x as i32, tile.y as i32, w, h).unwrap_or_else(|_| tetherly_core::ScreenRect::new(0, 0, 64, 64).unwrap()),
                                                    tetherly_core::PixelFormat::Rgba8,
                                                    64,
                                                    1,
                                                    &[tile],
                                                );
                                                if let Ok(f) = resent_frame.to_frame() {
                                                    let _ = sess.send_bounded(f).await;
                                                    node.shared.screen_tile_nack_tiles_retransmitted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                }
                                            }
                                        }
                                        ControlMsg::ResetScreenTileNackMode => {
                                            let mut cfg = node.shared.screen_tile_nack_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTileNackConfig::default();
                                            node.shared.screen_tile_resend_buffer.write().unwrap().clear();
                                            node.shared.screen_tile_nack_requests_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_nack_tiles_retransmitted.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_nack_degraded_commits.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TileNackSync { nack_requests, retransmitted_tiles, degraded_commits } => {
                                            node.shared.screen_tile_nack_requests_sent.store(*nack_requests, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_nack_tiles_retransmitted.store(*retransmitted_tiles, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_nack_degraded_commits.store(*degraded_commits, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTileSaliencyMode { enabled, high_threshold, low_threshold, drop_background_on_congestion } => {
                                            let mut cfg = node.shared.screen_tile_saliency_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.high_threshold = *high_threshold;
                                            cfg.low_threshold = *low_threshold;
                                            cfg.drop_background_on_congestion = *drop_background_on_congestion;
                                        }
                                        ControlMsg::ResetScreenTileSaliencyMode => {
                                            let mut cfg = node.shared.screen_tile_saliency_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTileSaliencyConfig::default();
                                            node.shared.screen_tile_saliency_critical_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_saliency_normal_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_saliency_background_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_saliency_background_skipped.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TileSaliencySync { critical_tiles, normal_tiles, background_tiles, background_tiles_skipped } => {
                                            node.shared.screen_tile_saliency_critical_tiles.store(*critical_tiles, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_saliency_normal_tiles.store(*normal_tiles, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_saliency_background_tiles.store(*background_tiles, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_saliency_background_skipped.store(*background_tiles_skipped, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTileLodMode { enabled, max_lod, auto_lod_on_congestion } => {
                                            let mut cfg = node.shared.screen_tile_lod_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.max_lod = *max_lod;
                                            cfg.auto_lod_on_congestion = *auto_lod_on_congestion;
                                        }
                                        ControlMsg::ResetScreenTileLodMode => {
                                            let mut cfg = node.shared.screen_tile_lod_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTileLodConfig::default();
                                            node.shared.screen_tile_lod0_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_lod1_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_lod2_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_lod_bytes_saved.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TileLodSync { bytes_saved, .. } => {
                                            node.shared.screen_tile_lod_bytes_saved.store(*bytes_saved, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTileBatchMode { enabled, target_chunk_bytes, pacing_interval_us } => {
                                            let mut cfg = node.shared.screen_tile_batch_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.target_chunk_bytes = *target_chunk_bytes;
                                            cfg.pacing_interval_us = *pacing_interval_us;
                                        }
                                        ControlMsg::ResetScreenTileBatchMode => {
                                            let mut cfg = node.shared.screen_tile_batch_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTileBatchConfig::default();
                                            node.shared.screen_tile_batches_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_chunks_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_batch_bytes_total.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_batch_pacing_pauses.store(0, std::sync::atomic::Ordering::Relaxed);
                                            *node.shared.screen_tile_batch_receiver_state.lock().unwrap() = None;
                                        }
                                        ControlMsg::TileBatchSync { batches_sent, chunks_sent, avg_chunk_bytes, pacing_pauses } => {
                                            node.shared.screen_tile_batches_sent.store(*batches_sent, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_chunks_sent.store(*chunks_sent, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_batch_bytes_total.store((*avg_chunk_bytes as u64).saturating_mul(*chunks_sent), std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_batch_pacing_pauses.store(*pacing_pauses, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetScreenTileMotionMode { enabled, max_displacement, min_match_ratio } => {
                                            let mut cfg = node.shared.screen_tile_motion_config.write().unwrap();
                                            cfg.enabled = *enabled;
                                            cfg.max_displacement = *max_displacement;
                                            cfg.min_match_ratio = *min_match_ratio;
                                        }
                                        ControlMsg::ResetScreenTileMotionMode => {
                                            let mut cfg = node.shared.screen_tile_motion_config.write().unwrap();
                                            *cfg = tetherly_core::ScreenTileMotionConfig::default();
                                            node.shared.screen_tile_motion_tiles_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_motion_fallback_tiles_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_motion_bytes_saved.store(0, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::TileMotionSync { motion_tiles, fallback_tiles, bytes_saved } => {
                                            node.shared.screen_tile_motion_tiles_sent.store(*motion_tiles, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_motion_fallback_tiles_sent.store(*fallback_tiles, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_tile_motion_bytes_saved.store(*bytes_saved, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        ControlMsg::SetStreamEncoder { codec, scale_pct, fps, profile, bitrate_kbps, qp_max } => {
                                            let next_h264 = match *codec {
                                                1 => Some(false),
                                                2 => Some(true),
                                                _ => None,
                                            };
                                            if let Some(use_h264) = next_h264 {
                                                if let Some(sel) = &node.shared.screen_encode_codec {
                                                    sel.set_want_h264(use_h264);
                                                }
                                                node.refresh_screen_codec();
                                                if use_h264 {
                                                    let mut tile_cfg = node.shared.screen_tile_config.write().unwrap();
                                                    if tile_cfg.enabled {
                                                        tile_cfg.enabled = false;
                                                    }
                                                }
                                            }
                                            {
                                                let is_auto_preset = *codec == 2
                                                    && *scale_pct == 100
                                                    && *fps == 60
                                                    && *profile == 2
                                                    && *bitrate_kbps == 6000
                                                    && *qp_max == 30;
                                                let mut engine = node.shared.screen_engine.lock().expect("screen");
                                                if is_auto_preset {
                                                    engine.set_matrix_mode(tetherly_core::ScreenMatrixMode::Auto);
                                                    engine.matrix_coordinator_mut().set_auto_fps(true);
                                                    engine.matrix_coordinator_mut().set_auto_scale(true);
                                                } else {
                                                    engine.set_matrix_mode(tetherly_core::ScreenMatrixMode::Manual);
                                                    engine.matrix_coordinator_mut().set_auto_fps(false);
                                                    engine.matrix_coordinator_mut().set_auto_scale(false);
                                                }
                                                if *scale_pct > 0 {
                                                    engine.set_scale_pct((*scale_pct).clamp(25, 100) as u32);
                                                }
                                                if *fps > 0 {
                                                    engine.set_fps((*fps).clamp(5, 60) as u32);
                                                }
                                                if *bitrate_kbps > 0 {
                                                    engine.set_bitrate_bps((*bitrate_kbps as u32).clamp(200, 20_000) * 1000);
                                                }
                                                let prof_opt = match *profile {
                                                    1 => Some(tetherly_core::ScreenContentProfile::Text),
                                                    2 => Some(tetherly_core::ScreenContentProfile::Motion),
                                                    _ => None,
                                                };
                                                if let Some(p) = prof_opt {
                                                    let actual_prof = engine.set_content_profile(p);
                                                    if let Some(sel) = &node.shared.screen_encode_codec {
                                                        sel.set_content_profile(actual_prof);
                                                    }
                                                    node.shared.screen_source.set_content_profile(actual_prof);
                                                }
                                                if *qp_max > 0 {
                                                    let max_q = (*qp_max).clamp(10, 51);
                                                    let min_q = max_q.saturating_sub(18).clamp(10, 32).min(max_q);
                                                    let (amin, amax) = engine.set_qp_range(min_q, max_q);
                                                    if let Some(sel) = &node.shared.screen_encode_codec {
                                                        sel.set_qp_range(amin, amax);
                                                    }
                                                    node.shared.screen_source.set_qp_range(amin, amax);
                                                }
                                            }
                                            node.shared.screen_bitrate_applied.store(true, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_fps_applied.store(true, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_scale_applied.store(true, std::sync::atomic::Ordering::Relaxed);
                                            node.shared.screen_profile_applied.store(true, std::sync::atomic::Ordering::Relaxed);
                                            *node.shared.screen_prev_frame.lock().expect("prev frame") = None;
                                            node.shared.screen_source.force_idr();
                                            if let Some(sel) = &node.shared.screen_encode_codec {
                                                sel.force_idr();
                                            }
                                            node.shared.screen_pump_wake.notify_one();
                                        }
                                        _ => {}
                                    }
                                    let is_start = matches!(msg, ControlMsg::Start);
                                    let is_switch_display =
                                        matches!(msg, ControlMsg::SwitchDisplay { .. });
                                    let (prev_state, reply, dynamic_bitrate, dynamic_fps, dynamic_scale) = {
                                        let mut engine = node
                                            .shared
                                            .screen_engine
                                            .lock()
                                            .expect("screen");
                                        let prev_state = engine.state();
                                        let reply = engine.on_control_with_time(msg, now_us);
                                        let bitrate = engine.bitrate_bps();
                                        let fps = engine.fps_target();
                                        let scale = engine.scale_pct();
                                        (prev_state, reply, bitrate, fps, scale)
                                    };
                                    if let Some(sel) = &node.shared.screen_encode_codec {
                                        if sel.bitrate_bps() != dynamic_bitrate {
                                            sel.set_bitrate_bps(dynamic_bitrate);
                                        }
                                        if sel.fps() != dynamic_fps {
                                            sel.set_fps(dynamic_fps);
                                        }
                                        if sel.scale_pct() != dynamic_scale {
                                            sel.set_scale_pct(dynamic_scale);
                                        }
                                    }
                                    node.shared.screen_source.set_bitrate_bps(dynamic_bitrate);
                                    node.shared.screen_source.set_fps(dynamic_fps);
                                    node.shared.screen_source.set_scale_pct(dynamic_scale);
                                    let cur_state = node.screen_state();
                                    let cur_allowed = matches!(
                                        cur_state,
                                        ScreenState::Allowed | ScreenState::Streaming
                                    );
                                    sync_screen_audio_capture(
                                        &node,
                                        peer_supports_audio,
                                        &mut audio_capture,
                                        &mut audio_rx,
                                    )
                                    .await;
                                    if cur_state.is_streaming() {
                                        if prev_state != ScreenState::Streaming {
                                            *node.shared.screen_prev_frame.lock().expect("prev frame") = None;
                                            node.shared.screen_source.force_idr();
                                            if let Some(sel) = &node.shared.screen_encode_codec {
                                                sel.force_idr();
                                            }
                                        }
                                        node.shared.screen_pump_wake.notify_one();
                                    }
                                    node.emit(UiEvent::screen_state_changed(
                                        cur_state.as_str(),
                                        cur_allowed,
                                        Some(sess.peer_id.to_string()),
                                    ));
                                    if let Ok(Some(reply)) = reply {
                                        if let Ok(f) = reply.to_frame() {
                                            let r_len = (f.payload.len() + 12) as u64;
                                            if sess.send_bounded(f).await.is_ok() {
                                                node.shared.telemetry.record_screen_tx(r_len);
                                            }
                                        }
                                    }
                                    if (is_start && cur_state.is_streaming()) || is_switch_display {
                                        *node
                                            .shared
                                            .screen_active_display_rect
                                            .lock()
                                            .expect("active_display_rect") =
                                            node.shared.screen_source.active_display_rect();
                                        if node.peer_has_cap(
                                            &peer_id,
                                            tetherly_core::SCREEN_DISPLAYS_CAP,
                                        ) {
                                            let active_display_id = node
                                                .shared
                                                .screen_active_display_id
                                                .load(std::sync::atomic::Ordering::Relaxed);
                                            let displays = node.local_screen_displays();
                                            if let Ok(f) = (tetherly_core::ScreenDisplaysFrame {
                                                active_display_id,
                                                displays,
                                            })
                                            .to_frame()
                                            {
                                                let d_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(d_len);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::info!(peer = %peer_id, %e, "screen host session recv ended");
                                close_reason = "recv_error";
                                break;
                            }
                        }
                    }
                }
            }
            tracing::info!(peer = %peer_id, reason = close_reason, "screen host session closed");
            // Session-owned teardown: registration lock covers the generation
            // check and every session-scoped slot/state mutation. No await is
            // allowed while ownership is being decided or state is cleared.
            let still_active = {
                let _registration = node.shared.screen_registration.lock().await;
                let current = node
                    .shared
                    .screen_session_gen
                    .load(std::sync::atomic::Ordering::SeqCst);
                if current == my_gen {
                    {
                        let mut engine = node.shared.screen_engine.lock().expect("screen");
                        engine.on_peer_gone();
                    }
                    *node.shared.screen_peer.lock().expect("screen_peer") = None;
                    *node.shared.screen_out.lock().await = None;
                    node.shared
                        .screen_privacy_enabled
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    node.shared
                        .screen_privacy_lock_input
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    node.shared
                        .screen_peer_recording
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    node.shared
                        .screen_peer_watermark_enforced
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    *node
                        .shared
                        .screen_active_display_rect
                        .lock()
                        .expect("active_display_rect") = None;
                    true
                } else {
                    false
                }
            };
            // Drop synchronous OS audio threads off async workers after releasing
            // `screen_peer` ownership.
            if audio_capture.is_some() || audio_player.is_some() {
                if audio_capture.is_some() {
                    audio_st.capture_active.store(false, Ordering::Release);
                    audio_st.capture_stops.fetch_add(1, Ordering::Relaxed);
                }
                let _ = tokio::task::spawn_blocking(move || {
                    let _cleanup = (audio_capture, audio_player);
                })
                .await;
            }
            if still_active {
                node.shared.screen_privacy_last_change_us.store(
                    node.shared.clock.unix_us(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                node.reset_screen_encoder_to_cfg();
                node.reset_screen_frame_buffers();
            }
            let final_state = node.screen_state();
            let final_allowed =
                matches!(final_state, ScreenState::Allowed | ScreenState::Streaming);
            if still_active {
                node.emit(UiEvent::screen_state_changed(
                    final_state.as_str(),
                    final_allowed,
                    None,
                ));
            }
        });
    }

    /// Visitor side of a 45720 session: this machine views a peer's screen.
    /// Reassembles `TMF1` fragments, decodes the codec, presents through the
    /// sink, and acks the sequence it accepted.
    pub(super) async fn attach_screen_client(&self, mut sess: ActiveSession) {
        let peer_id = sess.peer_id.clone();
        self.clear_screen_last_error();
        // Claim the shared ownership token before publishing any client slot.
        // This serializes replacement with both server and client teardown.
        let (my_client_gen, mut ctl_rx, mut client_frame_rx) = {
            let _registration = self.shared.screen_registration.lock().await;
            if self.is_blocked(peer_id.as_str()) {
                tracing::warn!(
                    peer = %peer_id,
                    "screen client attach aborted: peer blocked during admission"
                );
                return;
            }
            let gen = self
                .shared
                .screen_session_gen
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            self.shared
                .screen_client_gen
                .store(gen, std::sync::atomic::Ordering::SeqCst);
            let (ctl_tx, ctl_rx) = mpsc::channel::<ControlMsg>(SCREEN_QUEUE_DEPTH);
            let (client_frame_tx, client_frame_rx) =
                mpsc::channel::<InnerFrame>(SCREEN_QUEUE_DEPTH);
            let audio_st = self.shared.screen_audio();
            audio_st.frames_tx.store(0, Ordering::Relaxed);
            audio_st.frames_rx.store(0, Ordering::Relaxed);
            *self.shared.screen_ctl.lock().await = Some(ctl_tx);
            *self.shared.screen_client_out.lock().await = Some(client_frame_tx);
            *self.shared.screen_peer.lock().expect("screen_peer") = Some(peer_id.clone());
            *self
                .shared
                .screen_remote_displays
                .lock()
                .expect("remote_displays") = None;
            (gen, ctl_rx, client_frame_rx)
        };
        // A new screen session re-evaluates the ADR-078 bitrate tier.
        self.shared
            .screen_bitrate_applied
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.emit(UiEvent::screen_state_changed(
            "connected",
            false,
            Some(peer_id.to_string()),
        ));
        let initial_playout_mode = *self
            .shared
            .screen_playout_mode
            .lock()
            .expect("playout mode");
        let initial_cursor_mode = *self.shared.screen_cursor_mode.lock().expect("cursor mode");
        let initial_harq_mode = *self.shared.screen_harq_mode.lock().expect("harq mode");
        let initial_twcc_mode = *self.shared.screen_twcc_mode.lock().expect("twcc mode");
        let initial_probe_mode = *self.shared.screen_probe_mode.lock().expect("probe mode");
        let initial_sync_mode = *self.shared.screen_sync_mode.lock().expect("sync mode");
        let initial_latency_mode = *self
            .shared
            .screen_latency_mode
            .lock()
            .expect("latency mode");
        let mut receiver = ScreenReceiver::with_playout_mode(initial_playout_mode);
        receiver.set_cursor_mode(initial_cursor_mode);
        receiver.set_harq_mode(initial_harq_mode);
        receiver.set_twcc_mode(initial_twcc_mode);
        receiver.set_probe_mode(initial_probe_mode);
        receiver.set_sync_mode(initial_sync_mode);
        receiver.set_latency_mode(initial_latency_mode);
        let initial_tuning_mode = *self.shared.screen_tuning_mode.lock().expect("tuning mode");
        receiver.set_tuning_mode(initial_tuning_mode);
        let mut assembler = ScreenAssembler::new();
        let mut incomplete_since: Option<(u64, bool)> = None;
        tracing::info!(
            peer = %peer_id,
            playout = ?initial_playout_mode,
            "screen viewer session attached"
        );
        let mut stop = self.shared.shutdown.subscribe();
        let node = self.clone_handle();
        let mut playout_ticker = tokio::time::interval(std::time::Duration::from_millis(5));
        playout_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::spawn(async move {
            let mut first_frame_logged = false;
            let mut was_h264_fast_path = false;
            let mut awaiting_h264_idr = false;
            let mut audio_player: Option<crate::screen::audio::DesktopAudioPlayer> = None;
            let mut twcc_pending_since_us: Option<u64> = None;
            let mut was_playout_active = false;
            let mut last_session_touch_ms: u64 = 0;
            const SESSION_ACTIVITY_TOUCH_INTERVAL_MS: u64 = 5_000;
            let close_reason: &'static str;
            loop {
                let playout_active = Self::client_playout_tick_active(
                    incomplete_since,
                    receiver.playout_stats().buffered_frames,
                    twcc_pending_since_us.is_some(),
                );
                if playout_active && !was_playout_active {
                    playout_ticker.reset();
                }
                was_playout_active = playout_active;
                tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() {
                            close_reason = "shutdown";
                            break;
                        }
                    }
                    _ = playout_ticker.tick(), if playout_active => {
                        Self::sync_receiver_modes(&node, &mut receiver);
                        let now_us = node.shared.clock.unix_us();
                        if let Some((since_us, is_fec)) = incomplete_since {
                            let rtt_estimate_us = node
                                .shared
                                .screen_engine
                                .lock()
                                .map(|e| e.stats().rtt_latest_us.unwrap_or(20_000))
                                .unwrap_or(20_000);
                            let stall_us = rtt_estimate_us.clamp(20_000, 100_000);
                            if now_us.saturating_sub(since_us) >= stall_us {
                                let nack_opt = if is_fec {
                                    receiver.generate_nack_on_fec(now_us, rtt_estimate_us)
                                } else {
                                    receiver.generate_nack_on_frag(&assembler, now_us, rtt_estimate_us)
                                };
                                if let Some(nack) = nack_opt {
                                    *node.shared.screen_rx_stats.lock().expect("screen rx") =
                                        receiver.stats();
                                    if let Ok(nack_frame) = nack.to_inner() {
                                        let n_len = (nack_frame.payload.len() + 12) as u64;
                                        if sess.send_bounded(nack_frame).await.is_ok() {
                                            node.shared.telemetry.record_screen_tx(n_len);
                                        }
                                    }
                                    incomplete_since = Some((now_us, is_fec));
                                }
                            }
                        }
                        if receiver.twcc_mode() == tetherly_core::ScreenTwccMode::Disabled {
                            twcc_pending_since_us = None;
                        } else if let Some(twcc_fb) = receiver.generate_twcc_feedback(now_us) {
                            twcc_pending_since_us = (twcc_fb.packet_count >= 256).then_some(now_us);
                            *node.shared.screen_rx_stats.lock().expect("screen rx") = receiver.stats();
                            *node.shared.screen_seq_trace.lock().expect("seq trace") = receiver.trace_pairs();
                            *node.shared.screen_twcc_stats.lock().expect("twcc stats") = receiver.twcc_stats();
                            if let Ok(twcc_frame) = twcc_fb.to_inner() {
                                let t_len = (twcc_frame.payload.len() + 12) as u64;
                                if sess.send_bounded(twcc_frame).await.is_ok() {
                                    node.shared.telemetry.record_screen_tx(t_len);
                                }
                            }
                        } else if twcc_pending_since_us.is_some_and(|since| {
                            now_us.saturating_sub(since) >= receiver.twcc_mode().interval_us()
                        }) {
                            twcc_pending_since_us = None;
                        }
                        let mut played = false;
                        while let ScreenPlayoutAction::Play(ready_frame) = receiver.pop_playout(now_us) {
                            let log_tag = ready_frame.codec_tag;
                            node.present_and_record_frame(
                                ready_frame,
                                now_us,
                                log_tag,
                                &mut first_frame_logged,
                            );
                            played = true;
                        }
                        if played || receiver.playout_stats().buffered_frames > 0 {
                            *node.shared.screen_playout_stats.lock().expect("playout stats") = receiver.playout_stats();
                        }
                    }
                    ctl = ctl_rx.recv() => {
                        match ctl {
                            Some(msg) => {
                                if matches!(msg, ControlMsg::Start) {
                                    Self::sync_receiver_modes(&node, &mut receiver);
                                }
                                if matches!(msg, ControlMsg::ResetLatencyProfile) {
                                    receiver.reset_latency();
                                    *node.shared.screen_rx_stats.lock().expect("screen rx") = receiver.stats();
                                    *node.shared.screen_latency_stats.lock().expect("latency stats") = receiver.latency_report();
                                }
                                if let ControlMsg::SetTuningMode { mode } = msg {
                                    let m = ScreenTunerMode::from_tag(mode);
                                    *node.shared.screen_tuning_mode.lock().expect("tuning mode") = m;
                                    receiver.set_tuning_mode(m);
                                    *node.shared.screen_tuning_stats.lock().expect("tuning stats") = receiver.tuning_report();
                                }
                                if matches!(msg, ControlMsg::ResetTuningProfile) {
                                    receiver.reset_tuning();
                                    *node.shared.screen_tuning_stats.lock().expect("tuning stats") = receiver.tuning_report();
                                }
                                if let ControlMsg::SetRecordingState { active } = msg {
                                    node.shared
                                        .screen_peer_recording
                                        .store(active, std::sync::atomic::Ordering::Relaxed);
                                }
                                match msg.to_frame() {
                                    Ok(f) => {
                                        let f_len = (f.payload.len() + 12) as u64;
                                        if sess.send_bounded(f).await.is_err() {
                                            node.set_screen_last_error(
                                                "screen control send failed (connection closed)",
                                            );
                                            close_reason = "ctl_send_error";
                                            break;
                                        }
                                        node.shared.telemetry.record_screen_tx(f_len);
                                    }
                                    Err(_) => continue,
                                }
                            }
                            None => {
                                close_reason = "ctl_closed";
                                break;
                            }
                        }
                    }
                    client_frame = client_frame_rx.recv() => {
                        match client_frame {
                            Some(f) => {
                                let f_len = (f.payload.len() + 12) as u64;
                                if sess.send_bounded(f).await.is_err() {
                                    node.set_screen_last_error(
                                        "screen channel send failed (connection closed)",
                                    );
                                    close_reason = "frame_send_error";
                                    break;
                                }
                                node.shared.telemetry.record_screen_tx(f_len);
                            }
                            None => {
                                close_reason = "frame_closed";
                                break;
                            }
                        }
                    }
                    inbound = sess.recv_inner() => {
                        match inbound {
                            Ok(frame) => {
                                let f_len = (frame.payload.len() + 12) as u64;
                                node.shared.telemetry.record_screen_rx(f_len);
                                if frame.ty == TYPE_SCREEN_CONTROL {
                                    if let Ok(msg) = ControlMsg::from_frame(&frame) {
                                        if let ControlMsg::SetWatermarkState { enabled, host_enforced } = msg {
                                            let mut cfg = node.shared.screen_watermark.write().unwrap();
                                            cfg.enabled = enabled;
                                            cfg.host_enforced = host_enforced;
                                            node.shared.screen_peer_watermark_enforced.store(host_enforced, std::sync::atomic::Ordering::Relaxed);
                                            tracing::info!(enabled, host_enforced, "viewer received screen watermark state from host");
                                        }
                                        if let ControlMsg::SetRecordingState { active } = msg {
                                            node.shared.screen_peer_recording.store(active, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        if matches!(msg, ControlMsg::Stop) {
                                            // ADR-138: an unsolicited `Stop` from the host
                                            // on the control channel is the Start-refusal
                                            // reply (consent revoked mid-session). Latch
                                            // it so a pending remote-session start rolls
                                            // back instead of presenting a dead screen.
                                            // Ticket protocol: `screen_start` claims a
                                            // fresh ticket BEFORE sending Start and
                                            // records it as the open window; the reply
                                            // may only latch the refusal while the
                                            // window it belongs to is still open — a
                                            // leftover refusal from a PREVIOUS channel
                                            // arriving after a newer start claimed its
                                            // own ticket is discarded (m6_7 CI race).
                                            let current = node
                                                .shared
                                                .screen_start_ticket
                                                .load(std::sync::atomic::Ordering::SeqCst);
                                            if current % 2 == 1 {
                                                // Odd = a start attempt is in flight (its
                                                // claim made the value odd); latch the refusal.
                                                node.shared
                                                    .screen_start_refused
                                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                                                tracing::info!("viewer: host refused screen start (consent stop reply)");
                                            } else {
                                                tracing::info!("viewer: ignoring stale screen-start Stop reply (no start in flight)");
                                            }
                                        }
                                        match &msg {
                                            ControlMsg::SetLaserPointer { x, y, active, color_rgb } => {
                                                let state = if *active {
                                                    Some(tetherly_core::LaserPointerState {
                                                        x: *x,
                                                        y: *y,
                                                        active: true,
                                                        color_rgb: *color_rgb,
                                                        radius: 12,
                                                    })
                                                } else {
                                                    None
                                                };
                                                *node.shared.screen_laser_pointer.write().unwrap() = state;
                                                node.shared.screen_laser_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::ClearAnnotations => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if wb.policy().allow_peer_clear {
                                                    wb.clear();
                                                    node.shared.screen_annotations.write().unwrap().clear();
                                                }
                                            }
                                            ControlMsg::WhiteboardUndo { author_hash } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                let undone = if *author_hash == 0 {
                                                    wb.undo(None)
                                                } else {
                                                    let target = wb
                                                        .active_items()
                                                        .iter()
                                                        .rfind(|it| tetherly_core::hash_author(&it.author) == *author_hash)
                                                        .map(|it| it.author.clone());
                                                    wb.undo(target.as_deref())
                                                };
                                                if undone.is_some() {
                                                    node.shared.screen_whiteboard_undo_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                            ControlMsg::WhiteboardRedo { author_hash: _ } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                let redone = wb.redo(None);
                                                if redone.is_some() {
                                                    node.shared.screen_whiteboard_redo_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                            ControlMsg::SetWhiteboardPolicy {
                                                read_only,
                                                allow_peer_clear,
                                                max_items,
                                            } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                wb.set_policy(tetherly_core::WhiteboardPolicy {
                                                    read_only: *read_only,
                                                    allow_peer_clear: *allow_peer_clear,
                                                    max_items: *max_items,
                                                });
                                            }
                                            ControlMsg::SetScreenRoi { x, y, w, h } => {
                                                let mut roi = node.shared.screen_roi.write().unwrap();
                                                roi.active = true;
                                                roi.x = *x;
                                                roi.y = *y;
                                                roi.w = *w;
                                                roi.h = *h;
                                                node.shared.screen_roi_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::ResetScreenRoi => {
                                                let mut roi = node.shared.screen_roi.write().unwrap();
                                                roi.active = false;
                                                roi.zoom_percent = 100;
                                                node.shared.screen_roi_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenRoiZoom { zoom_percent } => {
                                                let mut roi = node.shared.screen_roi.write().unwrap();
                                                roi.zoom_percent = *zoom_percent;
                                                node.shared.screen_roi_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenColorMode { mode, threshold } => {
                                                let mut cfg = node.shared.screen_color_mode.write().unwrap();
                                                cfg.mode = tetherly_core::ScreenColorMode::from_tag(*mode);
                                                cfg.threshold = *threshold;
                                                node.shared.screen_color_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::ResetScreenColorMode => {
                                                let mut cfg = node.shared.screen_color_mode.write().unwrap();
                                                *cfg = tetherly_core::ScreenColorConfig::default();
                                                node.shared.screen_color_updates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenDeltaMode { enabled, keyframe_interval } => {
                                                let mut cfg = node.shared.screen_delta_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.keyframe_interval = *keyframe_interval;
                                                node.shared.screen_delta_counter.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::ResetScreenDeltaMode => {
                                                let mut cfg = node.shared.screen_delta_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenDeltaConfig::default();
                                                node.shared.screen_delta_counter.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenQualityMetricMode { enabled, sample_interval } => {
                                                let mut cfg = node.shared.screen_quality_metric_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.sample_interval = *sample_interval;
                                                node.shared.screen_metric_counter.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::ResetScreenQualityMetricMode => {
                                                let mut cfg = node.shared.screen_quality_metric_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenQualityMetricConfig::default();
                                                node.shared.screen_metric_counter.store(0, std::sync::atomic::Ordering::Relaxed);
                                                let mut state = node.shared.screen_quality_metric_state.write().unwrap();
                                                *state = ScreenQualityMetricState::default();
                                                *node.shared.screen_metric_ref_frame.write().unwrap() = None;
                                            }
                                            ControlMsg::SetScreenQoeMode { mode, target_psnr_db, target_ssim_pct } => {
                                                let qoe_mode = tetherly_core::ScreenQoeMode::from_tag(*mode);
                                                let mut qoe = node.shared.screen_qoe_controller.write().unwrap();
                                                let cfg = tetherly_core::ScreenQoeConfig {
                                                    mode: qoe_mode,
                                                    target_psnr_db: *target_psnr_db,
                                                    target_ssim_pct: *target_ssim_pct,
                                                };
                                                qoe.set_config(cfg);
                                                if qoe_mode.is_active() {
                                                    let mut metric_cfg = node.shared.screen_quality_metric_config.write().unwrap();
                                                    metric_cfg.enabled = true;
                                                }
                                            }
                                            ControlMsg::ResetScreenQoeMode => {
                                                let mut qoe = node.shared.screen_qoe_controller.write().unwrap();
                                                qoe.reset();
                                            }
                                            ControlMsg::SetScreenPirMode { mode, bands } => {
                                                let pir_mode = tetherly_core::ScreenPirMode::from_u8(*mode);
                                                let mut pir_cfg = node.shared.screen_pir_config.write().unwrap();
                                                pir_cfg.mode = pir_mode;
                                                pir_cfg.bands = *bands;
                                                if pir_mode == tetherly_core::ScreenPirMode::OnDemand {
                                                    node.shared.screen_pir_active_sweep.store(true, std::sync::atomic::Ordering::Relaxed);
                                                    node.shared.screen_pir_current_band.store(0, std::sync::atomic::Ordering::Relaxed);
                                                } else if pir_mode == tetherly_core::ScreenPirMode::Continuous {
                                                    node.shared.screen_pir_active_sweep.store(true, std::sync::atomic::Ordering::Relaxed);
                                                } else {
                                                    node.shared.screen_pir_active_sweep.store(false, std::sync::atomic::Ordering::Relaxed);
                                                }
                                            }
                                            ControlMsg::ResetScreenPirMode => {
                                                let mut pir_cfg = node.shared.screen_pir_config.write().unwrap();
                                                *pir_cfg = tetherly_core::ScreenPirConfig::default();
                                                node.shared.screen_pir_active_sweep.store(false, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_pir_current_band.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenLtrMode { enabled, auto_interval } => {
                                                let mut cfg = node.shared.screen_ltr_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.auto_interval = *auto_interval;
                                                if !*enabled {
                                                    *node.shared.screen_sender_ltr_canvas.write().unwrap() = None;
                                                    *node.shared.screen_receiver_ltr_canvas.write().unwrap() = None;
                                                    node.shared.screen_ltr_current_seq.store(0, std::sync::atomic::Ordering::Relaxed);
                                                    node.shared.screen_ltr_recovery_pending.store(false, std::sync::atomic::Ordering::Relaxed);
                                                }
                                            }
                                            ControlMsg::ResetScreenLtrMode => {
                                                let mut cfg = node.shared.screen_ltr_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenLtrConfig::default();
                                                *node.shared.screen_sender_ltr_canvas.write().unwrap() = None;
                                                *node.shared.screen_receiver_ltr_canvas.write().unwrap() = None;
                                                node.shared.screen_ltr_current_seq.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_ltr_recovery_pending.store(false, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::LtrRecoveryRequest { ltr_seq: _ } => {
                                                node.shared.screen_ltr_recoveries_requested.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_ltr_recovery_pending.store(true, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::LtrAnchorSync { ltr_seq } => {
                                                let cur_canvas = node.shared.screen_receiver_canvas.read().unwrap().clone();
                                                if let Some(canvas) = cur_canvas {
                                                    *node.shared.screen_receiver_ltr_canvas.write().unwrap() = Some(canvas);
                                                }
                                                node.shared.screen_ltr_current_seq.store(*ltr_seq, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_ltr_anchors_established.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenSvcMode { mode, drop_t1 } => {
                                                let mut cfg = node.shared.screen_svc_config.write().unwrap();
                                                cfg.mode = tetherly_core::ScreenSvcMode::from_u8(*mode);
                                                cfg.drop_t1 = *drop_t1;
                                                if !cfg.is_enabled() {
                                                    *node.shared.screen_sender_t0_canvas.write().unwrap() = None;
                                                    *node.shared.screen_receiver_t0_canvas.write().unwrap() = None;
                                                }
                                            }
                                            ControlMsg::ResetScreenSvcMode => {
                                                let mut cfg = node.shared.screen_svc_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenSvcConfig::default();
                                                *node.shared.screen_sender_t0_canvas.write().unwrap() = None;
                                                *node.shared.screen_receiver_t0_canvas.write().unwrap() = None;
                                                node.shared.screen_svc_t0_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_svc_t1_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_svc_t1_frames_dropped.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_svc_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SvcT1DropSync { dropped_count } => {
                                                node.shared.screen_svc_t1_frames_dropped.store(*dropped_count, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenMotionMode { enabled, max_displacement } => {
                                                let mut cfg = node.shared.screen_motion_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.max_displacement = (*max_displacement).clamp(
                                                    tetherly_core::SCREEN_MOTION_MIN_DISPLACEMENT,
                                                    tetherly_core::SCREEN_MOTION_MAX_DISPLACEMENT,
                                                );
                                                if !*enabled {
                                                    *node.shared.screen_sender_motion_canvas.write().unwrap() = None;
                                                }
                                            }
                                            ControlMsg::ResetScreenMotionMode => {
                                                let mut cfg = node.shared.screen_motion_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenMotionConfig::default();
                                                *node.shared.screen_sender_motion_canvas.write().unwrap() = None;
                                                node.shared.screen_motion_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_motion_fallback_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_motion_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::MotionScrollSync { scroll_frames_sent } => {
                                                node.shared.screen_motion_frames_sent.store(*scroll_frames_sent, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTileMode { enabled, tile_size } => {
                                                let mut cfg = node.shared.screen_tile_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.tile_size = (*tile_size).clamp(
                                                    tetherly_core::SCREEN_TILE_MIN_SIZE,
                                                    tetherly_core::SCREEN_TILE_MAX_SIZE,
                                                );
                                                if !*enabled {
                                                    *node.shared.screen_sender_tile_canvas.write().unwrap() = None;
                                                }
                                            }
                                            ControlMsg::ResetScreenTileMode => {
                                                let mut cfg = node.shared.screen_tile_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTileConfig::default();
                                                *node.shared.screen_sender_tile_canvas.write().unwrap() = None;
                                                node.shared.screen_tile_frames_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_dirty_tiles_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_skipped_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TileGridSync { tiles_sent } => {
                                                node.shared.screen_tile_dirty_tiles_sent.store(*tiles_sent, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTileCacheMode { enabled, max_entries } => {
                                                node.apply_set_screen_tile_cache_mode(*enabled, *max_entries);
                                            }
                                            ControlMsg::ResetScreenTileCacheMode => {
                                                node.apply_reset_screen_tile_cache_mode();
                                            }
                                            ControlMsg::TileCacheSync { hits } => {
                                                node.shared.screen_tile_cache_hits.store(*hits, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenFocusMode { enabled, mode, radius, peripheral_skip_ratio } => {
                                                let mut cfg = node.shared.screen_focus_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.mode = tetherly_core::ScreenFocusMode::from_u8(*mode);
                                                cfg.radius = (*radius).clamp(
                                                    tetherly_core::SCREEN_FOCUS_MIN_RADIUS,
                                                    tetherly_core::SCREEN_FOCUS_MAX_RADIUS,
                                                );
                                                cfg.peripheral_skip_ratio = (*peripheral_skip_ratio).clamp(
                                                    0,
                                                    tetherly_core::SCREEN_FOCUS_MAX_SKIP_RATIO,
                                                );
                                            }
                                            ControlMsg::SetScreenFocusBox { box_x, box_y, box_w, box_h } => {
                                                let mut cfg = node.shared.screen_focus_config.write().unwrap();
                                                cfg.box_x = *box_x;
                                                cfg.box_y = *box_y;
                                                cfg.box_w = *box_w;
                                                cfg.box_h = *box_h;
                                            }
                                            ControlMsg::ResetScreenFocusMode => {
                                                let mut cfg = node.shared.screen_focus_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenFocusConfig::default();
                                                node.shared.screen_focus_tiles_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_focus_peripheral_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_focus_peripheral_skipped.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_focus_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::FocusSync { focus_tiles_sent } => {
                                                node.shared.screen_focus_tiles_sent.store(*focus_tiles_sent, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::FocusPeripheralSync { peripheral_skipped } => {
                                                node.shared.screen_focus_peripheral_skipped.store(*peripheral_skipped, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTilePaletteMode { enabled, max_colors, enable_rle } => {
                                                let mut cfg = node.shared.screen_tile_palette_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.max_colors = (*max_colors).clamp(2, 16);
                                                cfg.enable_rle = *enable_rle;
                                            }
                                            ControlMsg::ResetScreenTilePaletteMode => {
                                                let mut cfg = node.shared.screen_tile_palette_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTilePaletteConfig::default();
                                                node.shared.screen_tile_palette_solid_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_palette_bilevel_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_palette_palette_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_palette_truecolor_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_palette_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TilePaletteSync { saved_bytes, .. } => {
                                                node.shared.screen_tile_palette_saved_bytes.store(*saved_bytes, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTilePredictMode { enabled, filter_mode, enable_rct } => {
                                                let mut cfg = node.shared.screen_tile_predict_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.filter_mode = tetherly_core::ScreenTilePredictFilter::from_u8(*filter_mode);
                                                cfg.enable_rct = *enable_rct;
                                            }
                                            ControlMsg::ResetScreenTilePredictMode => {
                                                let mut cfg = node.shared.screen_tile_predict_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTilePredictConfig::default();
                                                node.shared.screen_tile_predict_tiles_count.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_predict_saved_bytes.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TilePredictSync { saved_bytes, .. } => {
                                                node.shared.screen_tile_predict_saved_bytes.store(*saved_bytes, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTilePresentMode { enabled, vsync_mode, double_buffer, tear_prevention } => {
                                                let mut cfg = node.shared.screen_tile_present_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.vsync_mode = tetherly_core::ScreenTilePresentVsyncMode::from_u8(*vsync_mode);
                                                cfg.double_buffer = *double_buffer;
                                                cfg.tear_prevention = *tear_prevention;
                                            }
                                            ControlMsg::ResetScreenTilePresentMode => {
                                                let mut cfg = node.shared.screen_tile_present_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTilePresentConfig::default();
                                                node.shared.screen_tile_present_committed_txs.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_present_swapped_frames.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_present_torn_prevented.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_present_total_latency_us.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TilePresentSync { committed_txs, swapped_frames } => {
                                                node.shared.screen_tile_present_committed_txs.store(*committed_txs, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_present_swapped_frames.store(*swapped_frames, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TileNackRequest { seq, tile_index, .. } => {
                                                let tile_opt = {
                                                    let buf = node.shared.screen_tile_resend_buffer.read().unwrap();
                                                    buf.get_tile(*seq, *tile_index)
                                                };
                                                if let Some(tile) = tile_opt {
                                                    let w = tile.w.max(64);
                                                    let h = tile.h.max(64);
                                                    let resent_frame = tetherly_core::ScreenFrame::encode_tile_grid(
                                                        *seq as u64,
                                                        tetherly_core::ScreenRect::new(tile.x as i32, tile.y as i32, w, h).unwrap_or_else(|_| tetherly_core::ScreenRect::new(0, 0, 64, 64).unwrap()),
                                                        tetherly_core::PixelFormat::Rgba8,
                                                        64,
                                                        1,
                                                        &[tile],
                                                    );
                                                    if let Ok(f) = resent_frame.to_frame() {
                                                        let _ = sess.send_bounded(f).await;
                                                        node.shared.screen_tile_nack_tiles_retransmitted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                    }
                                                }
                                            }
                                            ControlMsg::ResetScreenTileNackMode => {
                                                let mut cfg = node.shared.screen_tile_nack_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTileNackConfig::default();
                                                node.shared.screen_tile_resend_buffer.write().unwrap().clear();
                                                node.shared.screen_tile_nack_requests_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_nack_tiles_retransmitted.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_nack_degraded_commits.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TileNackSync { nack_requests, retransmitted_tiles, degraded_commits } => {
                                                node.shared.screen_tile_nack_requests_sent.store(*nack_requests, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_nack_tiles_retransmitted.store(*retransmitted_tiles, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_nack_degraded_commits.store(*degraded_commits, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTileSaliencyMode { enabled, high_threshold, low_threshold, drop_background_on_congestion } => {
                                                let mut cfg = node.shared.screen_tile_saliency_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.high_threshold = *high_threshold;
                                                cfg.low_threshold = *low_threshold;
                                                cfg.drop_background_on_congestion = *drop_background_on_congestion;
                                            }
                                            ControlMsg::ResetScreenTileSaliencyMode => {
                                                let mut cfg = node.shared.screen_tile_saliency_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTileSaliencyConfig::default();
                                                node.shared.screen_tile_saliency_critical_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_saliency_normal_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_saliency_background_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_saliency_background_skipped.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TileSaliencySync { critical_tiles, normal_tiles, background_tiles, background_tiles_skipped } => {
                                                node.shared.screen_tile_saliency_critical_tiles.store(*critical_tiles, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_saliency_normal_tiles.store(*normal_tiles, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_saliency_background_tiles.store(*background_tiles, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_saliency_background_skipped.store(*background_tiles_skipped, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTileLodMode { enabled, max_lod, auto_lod_on_congestion } => {
                                                let mut cfg = node.shared.screen_tile_lod_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.max_lod = *max_lod;
                                                cfg.auto_lod_on_congestion = *auto_lod_on_congestion;
                                            }
                                            ControlMsg::ResetScreenTileLodMode => {
                                                let mut cfg = node.shared.screen_tile_lod_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTileLodConfig::default();
                                                node.shared.screen_tile_lod0_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_lod1_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_lod2_tiles.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_lod_bytes_saved.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TileLodSync { bytes_saved, .. } => {
                                                node.shared.screen_tile_lod_bytes_saved.store(*bytes_saved, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTileBatchMode { enabled, target_chunk_bytes, pacing_interval_us } => {
                                                let mut cfg = node.shared.screen_tile_batch_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.target_chunk_bytes = *target_chunk_bytes;
                                                cfg.pacing_interval_us = *pacing_interval_us;
                                            }
                                            ControlMsg::ResetScreenTileBatchMode => {
                                                let mut cfg = node.shared.screen_tile_batch_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTileBatchConfig::default();
                                                node.shared.screen_tile_batches_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_chunks_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_batch_bytes_total.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_batch_pacing_pauses.store(0, std::sync::atomic::Ordering::Relaxed);
                                                *node.shared.screen_tile_batch_receiver_state.lock().unwrap() = None;
                                            }
                                            ControlMsg::TileBatchSync { batches_sent, chunks_sent, avg_chunk_bytes, pacing_pauses } => {
                                                node.shared.screen_tile_batches_sent.store(*batches_sent, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_chunks_sent.store(*chunks_sent, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_batch_bytes_total.store((*avg_chunk_bytes as u64).saturating_mul(*chunks_sent), std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_batch_pacing_pauses.store(*pacing_pauses, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::SetScreenTileMotionMode { enabled, max_displacement, min_match_ratio } => {
                                                let mut cfg = node.shared.screen_tile_motion_config.write().unwrap();
                                                cfg.enabled = *enabled;
                                                cfg.max_displacement = *max_displacement;
                                                cfg.min_match_ratio = *min_match_ratio;
                                            }
                                            ControlMsg::ResetScreenTileMotionMode => {
                                                let mut cfg = node.shared.screen_tile_motion_config.write().unwrap();
                                                *cfg = tetherly_core::ScreenTileMotionConfig::default();
                                                node.shared.screen_tile_motion_tiles_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_motion_fallback_tiles_sent.store(0, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_motion_bytes_saved.store(0, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            ControlMsg::TileMotionSync { motion_tiles, fallback_tiles, bytes_saved } => {
                                                node.shared.screen_tile_motion_tiles_sent.store(*motion_tiles, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_motion_fallback_tiles_sent.store(*fallback_tiles, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_tile_motion_bytes_saved.store(*bytes_saved, std::sync::atomic::Ordering::Relaxed);
                                            }
                                            _ => {}
                                        }
                                    }
                                    continue;
                                }
                                if frame.ty == tetherly_core::TYPE_SCREEN_ANNOTATION {
                                    if !matches!(
                                        node.screen_state(),
                                        ScreenState::Allowed | ScreenState::Streaming
                                    ) {
                                        warn!(peer = %peer_id, "ignoring pre-consent screen annotation frame");
                                        continue;
                                    }
                                    if let Ok(msg) = tetherly_core::ScreenAnnotationMsg::from_frame(&frame) {
                                        match msg {
                                            tetherly_core::ScreenAnnotationMsg::Add(item) => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    let _ = wb.add_item(item);
                                                    node.shared.screen_annotation_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Remove { id } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    wb.active_items_mut().retain(|it| it.id != id);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Undo { author } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    let a_opt = if author.is_empty() { None } else { Some(author.as_str()) };
                                                    let undone = wb.undo(a_opt);
                                                    if undone.is_some() {
                                                        node.shared.screen_whiteboard_undo_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                        *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                    }
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Redo { author } => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    let a_opt = if author.is_empty() { None } else { Some(author.as_str()) };
                                                    let redone = wb.redo(a_opt);
                                                    if redone.is_some() {
                                                        node.shared.screen_whiteboard_redo_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                        *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                    }
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Clear => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only && wb.policy().allow_peer_clear {
                                                    wb.clear();
                                                    node.shared.screen_annotations.write().unwrap().clear();
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Snapshot(snapshot) => {
                                                let mut wb = node.shared.screen_whiteboard.write().unwrap();
                                                if !wb.policy().read_only {
                                                    let _ = wb.import_snapshot(snapshot, true);
                                                    *node.shared.screen_annotations.write().unwrap() = wb.active_items().to_vec();
                                                }
                                            }
                                            tetherly_core::ScreenAnnotationMsg::Policy(policy) => {
                                                warn!(peer = %peer_id, ?policy, "host ignored peer ScreenAnnotationMsg::Policy override");
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if frame.ty == tetherly_core::TYPE_SCREEN_CURSOR {
                                    if let Ok(update) = tetherly_core::ScreenCursorUpdate::from_frame(&frame) {
                                        Self::sync_receiver_modes(&node, &mut receiver);
                                        receiver.on_cursor(update);
                                        *node.shared.screen_cursor_stats.lock().expect("cursor stats") = receiver.cursor_stats();
                                        *node.shared.screen_rx_stats.lock().expect("screen rx") = receiver.stats();
                                    }
                                    continue;
                                }
                                if frame.ty == TYPE_SCREEN_PROBE {
                                    if let Ok(probe) = ScreenProbePacket::decode(&frame.payload) {
                                        Self::sync_receiver_modes(&node, &mut receiver);
                                        let now_us = node.shared.clock.unix_us();
                                        let probe_seq = probe.transport_seq;
                                        receiver.on_probe_packet_with_time(probe, now_us);
                                        if probe_seq > 0
                                            && receiver.twcc_mode()
                                                != tetherly_core::ScreenTwccMode::Disabled
                                        {
                                            twcc_pending_since_us.get_or_insert(now_us);
                                        }
                                        *node.shared.screen_probe_stats.lock().expect("probe stats") = receiver.probe_stats();
                                        *node.shared.screen_rx_stats.lock().expect("screen rx") = receiver.stats();
                                        if let Some(twcc_fb) = receiver.generate_twcc_feedback(now_us) {
                                            twcc_pending_since_us = (twcc_fb.packet_count >= 256).then_some(now_us);
                                            *node.shared.screen_twcc_stats.lock().expect("twcc stats") = receiver.twcc_stats();
                                            if let Ok(twcc_frame) = twcc_fb.to_inner() {
                                                let t_len = (twcc_frame.payload.len() + 12) as u64;
                                                if sess.send_bounded(twcc_frame).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(t_len);
                                                }
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if frame.ty == TYPE_SCREEN_SYNC {
                                    if let Ok(sync_beacon) = ScreenAudioSyncFrame::decode(&frame.payload) {
                                        Self::sync_receiver_modes(&node, &mut receiver);
                                        let now_us = node.shared.clock.unix_us();
                                        receiver.on_sync_beacon_with_time(&sync_beacon, now_us);
                                        *node.shared.screen_sync_stats.lock().expect("sync stats") = receiver.sync_stats();
                                        *node.shared.screen_rx_stats.lock().expect("screen rx") = receiver.stats();
                                        *node.shared.screen_playout_stats.lock().expect("playout stats") = receiver.playout_stats();
                                    }
                                    continue;
                                }
                                if frame.ty == tetherly_core::TYPE_SCREEN_DISPLAYS {
                                    if let Ok(df) =
                                        tetherly_core::ScreenDisplaysFrame::from_frame(&frame)
                                    {
                                        node.shared
                                            .screen_active_display_id
                                            .store(df.active_display_id, Ordering::Relaxed);
                                        *node
                                            .shared
                                            .screen_remote_displays
                                            .lock()
                                            .expect("remote_displays") =
                                            Some((df.active_display_id, df.displays));
                                        node.emit(UiEvent::screen_state_changed(
                                            "displays_updated",
                                            false,
                                            Some(peer_id.to_string()),
                                        ));
                                    }
                                    continue;
                                }
                                if frame.ty == TYPE_SCREEN_PROFILE {
                                    if let Ok(profile) = ScreenProfileFrame::decode(&frame.payload) {
                                        Self::sync_receiver_modes(&node, &mut receiver);
                                        receiver.on_profile_frame(&profile);
                                        *node.shared.screen_latency_stats.lock().expect("latency stats") = receiver.latency_report();
                                        *node.shared.screen_tuning_stats.lock().expect("tuning stats") = receiver.tuning_report();
                                        *node.shared.screen_rx_stats.lock().expect("screen rx") = receiver.stats();
                                    }
                                    continue;
                                }
                                if frame.ty == tetherly_core::TYPE_SCREEN_AUDIO {
                                    Node::handle_inbound_screen_audio(
                                        &node,
                                        &frame,
                                        &mut audio_player,
                                    )
                                    .await;
                                    continue;
                                }
                                if !tetherly_core::is_screen_type(frame.ty) {
                                    if frame.flags & tetherly_core::frame::FLAG_MUST_UNDERSTAND != 0 {
                                        tracing::warn!(
                                            ty = frame.ty,
                                            "unsupported must-understand screen frame type; closing viewer"
                                        );
                                        node.set_screen_last_error(format!(
                                            "unsupported must-understand screen frame type: {}",
                                            frame.ty
                                        ));
                                        close_reason = "must_understand_error";
                                        break;
                                    }
                                    tracing::debug!(
                                        ty = frame.ty,
                                        "ignoring unknown screen frame type"
                                    );
                                    continue;
                                }
                                Self::sync_receiver_modes(&node, &mut receiver);
                                let assembled_opt = if frame.ty == TYPE_SCREEN_FEC {
                                    let now_us = node.shared.clock.unix_us();
                                    match ScreenFecShard::from_inner_frame(&frame) {
                                        Ok(shard) => {
                                            let shard_seq = shard.transport_seq;
                                            match receiver.on_fec_shard_with_time(shard, now_us) {
                                                Ok(opt) => {
                                                    if shard_seq > 0
                                                        && receiver.twcc_mode()
                                                            != tetherly_core::ScreenTwccMode::Disabled
                                                    {
                                                        twcc_pending_since_us.get_or_insert(now_us);
                                                    }
                                                    *node.shared.screen_rx_stats.lock().expect("screen rx") = receiver.stats();
                                                    opt
                                                }
                                                Err(e) => {
                                                    tracing::warn!(%e, "screen fec assembler error; closing viewer");
                                                    node.set_screen_last_error(format!(
                                                        "screen FEC assembler error: {e}"
                                                    ));
                                                    close_reason = "fec_error";
                                                    break;
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            tracing::warn!(%e, "invalid screen fec shard frame");
                                            continue;
                                        }
                                    }
                                } else {
                                    match assembler.push(&frame) {
                                        Ok(opt) => opt,
                                        Err(e) => {
                                            tracing::warn!(%e, "screen assembler error; closing viewer");
                                            node.set_screen_last_error(format!(
                                                "screen frame assembler error: {e}"
                                            ));
                                            close_reason = "assembler_error";
                                            break;
                                        }
                                    }
                                };
                                let now_us = node.shared.clock.unix_us();
                                if let Some(twcc_fb) = receiver.generate_twcc_feedback(now_us) {
                                    twcc_pending_since_us = (twcc_fb.packet_count >= 256).then_some(now_us);
                                    *node.shared.screen_rx_stats.lock().expect("screen rx") = receiver.stats();
                                    *node.shared.screen_twcc_stats.lock().expect("twcc stats") = receiver.twcc_stats();
                                    if let Ok(twcc_frame) = twcc_fb.to_inner() {
                                        let t_len = (twcc_frame.payload.len() + 12) as u64;
                                        if sess.send_bounded(twcc_frame).await.is_ok() {
                                            node.shared.telemetry.record_screen_tx(t_len);
                                        }
                                    }
                                }
                                if assembled_opt.is_none() {
                                    let is_fec = frame.ty == TYPE_SCREEN_FEC;
                                    match &mut incomplete_since {
                                        Some((_, prev_fec)) => *prev_fec = is_fec,
                                        None => incomplete_since = Some((now_us, is_fec)),
                                    }
                                }
                                if let Some(sf) = assembled_opt {
                                    incomplete_since = None;
                                    if receiver.harq_stats().nacks_sent > 0 {
                                        receiver.record_recovered_frame();
                                        *node.shared.screen_rx_stats.lock().expect("screen rx") =
                                            receiver.stats();
                                    }
                                    // Ordering gate: a frame no newer than the last
                                    // accepted one is a stale duplicate (a NACK
                                    // retransmission racing the original, a whole
                                    // keyframe replayed by recovery). It must not
                                    // reach *any* decoder below: the canvas is the
                                    // reference picture for tile and delta frames,
                                    // so rebuilding it from an older frame rewinds
                                    // it and every following delta then decodes on
                                    // the wrong base — a permanently corrupt view.
                                    // `apply` still records the drop, but nothing
                                    // is decoded, applied to the canvas or pushed
                                    // to playout.
                                    if sf.seq <= receiver.last_seq() {
                                        let _ = receiver.apply(&sf);
                                        *node.shared.screen_rx_stats.lock().expect("screen rx") =
                                            receiver.stats();
                                        continue;
                                    }
                                    let codec_tag = sf.codec_tag;
                                    if codec_tag == tetherly_core::SCREEN_COMPRESS_H264 {
                                        let is_idr = h264_annex_b_is_idr(&sf.bytes);
                                        let embedded = node
                                            .shared
                                            .screen_embedded_viewer
                                            .load(Ordering::Relaxed);
                                        let h264_last_ms = node
                                            .shared
                                            .screen_h264_consumer_last_ms
                                            .load(Ordering::Acquire);
                                        let now_mono_stamp =
                                            node.shared.clock.monotonic_ms().saturating_add(1);
                                        let h264_consumer_active = h264_last_ms > 0
                                            && now_mono_stamp.saturating_sub(h264_last_ms) <= 3000;
                                        let recording_active = node
                                            .shared
                                            .screen_recording
                                            .try_lock()
                                            .map(|g| g.is_some())
                                            .unwrap_or(true);
                                        let watermark_active =
                                            node.shared.screen_watermark.read().unwrap().enabled
                                                || node
                                                    .shared
                                                    .screen_peer_watermark_enforced
                                                    .load(Ordering::Relaxed);
                                        let annotations_active = !node
                                            .shared
                                            .screen_annotations
                                            .read()
                                            .unwrap()
                                            .is_empty();
                                        let laser_active = node
                                            .shared
                                            .screen_laser_pointer
                                            .read()
                                            .unwrap()
                                            .as_ref()
                                            .is_some_and(|l| l.active);
                                        if !watermark_active && !annotations_active && !laser_active
                                        {
                                            node.publish_screen_h264_unit(
                                                crate::runtime::H264AccessUnit {
                                                    seq: sf.seq,
                                                    width: sf.rect.w,
                                                    height: sf.rect.h,
                                                    is_idr,
                                                    ts_us: node.shared.clock.unix_us(),
                                                    data: sf.bytes.clone(),
                                                },
                                            );
                                        } else {
                                            let mut h264_q = node
                                                .shared
                                                .screen_last_h264
                                                .lock()
                                                .expect("last_h264");
                                            if !h264_q.is_empty() {
                                                h264_q.clear();
                                                node.shared
                                                    .screen_h264_discontinuity
                                                    .store(true, Ordering::Release);
                                            }
                                        }
                                        let use_fast_path = embedded
                                            && h264_consumer_active
                                            && !recording_active
                                            && !watermark_active
                                            && !annotations_active
                                            && !laser_active;
                                        if use_fast_path {
                                            was_h264_fast_path = true;
                                            awaiting_h264_idr = false;
                                            let is_gap = receiver.last_seq() != 0
                                                && sf.seq > receiver.last_seq() + 1;
                                            match receiver.apply(&sf) {
                                                Ok(acked) => {
                                                    node.touch_remote_session_for_peer_throttled(
                                                        peer_id.as_str(),
                                                        &mut last_session_touch_ms,
                                                        SESSION_ACTIVITY_TOUCH_INTERVAL_MS,
                                                    );
                                                    *node
                                                        .shared
                                                        .screen_rx_stats
                                                        .lock()
                                                        .expect("screen rx") = receiver.stats();
                                                    *node
                                                        .shared
                                                        .screen_latency_stats
                                                        .lock()
                                                        .expect("latency stats") =
                                                        receiver.latency_report();
                                                    if is_gap {
                                                        let req = ControlMsg::KeyframeRequest;
                                                        if let Ok(f) = req.to_frame() {
                                                            let r_len = (f.payload.len() + 12) as u64;
                                                            if sess.send_bounded(f).await.is_ok() {
                                                                node.shared
                                                                    .telemetry
                                                                    .record_screen_tx(r_len);
                                                            }
                                                        }
                                                    }
                                                    if let Some(seq) = acked {
                                                        node.shared
                                                            .screen_last_rx_codec_tag
                                                            .store(codec_tag, Ordering::Relaxed);
                                                        node.clear_screen_last_error();
                                                        if !first_frame_logged {
                                                            first_frame_logged = true;
                                                            tracing::info!(
                                                                seq = sf.seq,
                                                                codec_tag,
                                                                w = sf.rect.w,
                                                                h = sf.rect.h,
                                                                is_idr,
                                                                "first H.264 screen frame forwarded (WebCodecs pass-through)"
                                                            );
                                                        }
                                                        let ack = ControlMsg::Ack { seq };
                                                        if let Ok(f) = ack.to_frame() {
                                                            let a_len =
                                                                (f.payload.len() + 12) as u64;
                                                            if sess.send_bounded(f).await.is_ok() {
                                                                node.shared
                                                                    .telemetry
                                                                    .record_screen_tx(a_len);
                                                            }
                                                        }
                                                    }
                                                    continue;
                                                }
                                                Err(e) => {
                                                    tracing::warn!(
                                                        %e,
                                                        "screen receiver rejected frame; closing viewer"
                                                    );
                                                    node.set_screen_last_error(format!(
                                                        "screen receiver rejected frame: {e}"
                                                    ));
                                                    close_reason = "receiver_error";
                                                    break;
                                                }
                                            }
                                        }
                                        if was_h264_fast_path {
                                            was_h264_fast_path = false;
                                            awaiting_h264_idr = true;
                                            let _ = node
                                                .shared
                                                .screen_codec_h264
                                                .decompress_frame(&[], 0, 0, 0);
                                            let req = ControlMsg::KeyframeRequest;
                                            if let Ok(f) = req.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared
                                                        .telemetry
                                                        .record_screen_tx(r_len);
                                                }
                                            }
                                        }
                                        if awaiting_h264_idr {
                                            if !is_idr {
                                                if let Ok(opt_seq) = receiver.apply(&sf) {
                                                    node.touch_remote_session_for_peer_throttled(
                                                        peer_id.as_str(),
                                                        &mut last_session_touch_ms,
                                                        SESSION_ACTIVITY_TOUCH_INTERVAL_MS,
                                                    );
                                                    if let Some(ack_seq) = opt_seq {
                                                        *node
                                                            .shared
                                                            .screen_rx_stats
                                                            .lock()
                                                            .expect("screen rx") = receiver.stats();
                                                        let ack = ControlMsg::Ack { seq: ack_seq };
                                                        if let Ok(f) = ack.to_frame() {
                                                            let a_len = (f.payload.len() + 12) as u64;
                                                            if sess.send_bounded(f).await.is_ok() {
                                                                node.shared
                                                                    .telemetry
                                                                    .record_screen_tx(a_len);
                                                            }
                                                        }
                                                    }
                                                }
                                                continue;
                                            }
                                            awaiting_h264_idr = false;
                                        }
                                    } else {
                                        was_h264_fast_path = false;
                                        awaiting_h264_idr = false;
                                    }
                                    // Decode by the frame's wire tag:
                                    // zstd (1) or H.264 (3, ADR-079).
                                    let present_frame = if sf.codec_tag == tetherly_core::SCREEN_COMPRESS_MOTION_SCROLL
                                        || sf.codec_tag == tetherly_core::SCREEN_COMPRESS_TILE_GRID
                                        || sf.codec_tag == tetherly_core::SCREEN_COMPRESS_TILE_CACHE
                                        || sf.codec_tag == tetherly_core::SCREEN_COMPRESS_TILE_BATCH
                                    {
                                        sf
                                    } else if sf.compressed() {
                                        let codec = if sf.codec_tag
                                            == tetherly_core::SCREEN_COMPRESS_H264
                                        {
                                            node.shared.screen_codec_h264.clone()
                                        } else {
                                            node.shared.screen_codec.clone()
                                        };
                                        let (sf, decomp_res) = match tokio::task::spawn_blocking(
                                            move || {
                                                let expected_len = sf.raw_len();
                                                let res = codec.decompress_frame(
                                                    &sf.bytes,
                                                    sf.rect.w,
                                                    sf.rect.h,
                                                    expected_len,
                                                );
                                                (sf, res)
                                            },
                                        )
                                        .await
                                        {
                                            Ok(pair) => pair,
                                            Err(join) => {
                                                tracing::warn!(%join, "screen decode task panicked; closing viewer");
                                                node.set_screen_last_error(format!(
                                                    "screen decode task: {join}"
                                                ));
                                                close_reason = "decode_task_error";
                                                break;
                                            }
                                        };
                                        match decomp_res {
                                            Ok(raw) if raw.is_empty() => {
                                                // Decoder buffered SPS/PPS or reference frame (Ok(None));
                                                // ACK the sequence so sender in_flight never leaks.
                                                tracing::debug!(
                                                    seq = sf.seq,
                                                    codec_tag,
                                                    "screen decoder buffered frame without output; acknowledging"
                                                );
                                                if let Ok(opt_seq) = receiver.apply(&sf) {
                                                    node.touch_remote_session_for_peer_throttled(
                                                        peer_id.as_str(),
                                                        &mut last_session_touch_ms,
                                                        SESSION_ACTIVITY_TOUCH_INTERVAL_MS,
                                                    );
                                                    if let Some(ack_seq) = opt_seq {
                                                        *node.shared.screen_rx_stats.lock().expect("screen rx") =
                                                            receiver.stats();
                                                        let ack = ControlMsg::Ack { seq: ack_seq };
                                                        if let Ok(f) = ack.to_frame() {
                                                            let a_len = (f.payload.len() + 12) as u64;
                                                            if sess.send_bounded(f).await.is_ok() {
                                                                node.shared.telemetry.record_screen_tx(a_len);
                                                            }
                                                        }
                                                    }
                                                }
                                                continue;
                                            }
                                            Ok(raw) => ScreenFrame {
                                                bytes: raw,
                                                codec_tag: tetherly_core::SCREEN_COMPRESS_NONE,
                                                ..sf
                                            },
                                            Err(e) => {
                                                tracing::warn!(%e, seq = sf.seq, "screen decompress failed; requesting keyframe recovery");
                                                node.set_screen_last_error(format!(
                                                    "screen decode error on seq {}: {e}",
                                                    sf.seq
                                                ));
                                                let req = ControlMsg::KeyframeRequest;
                                                if let Ok(f) = req.to_frame() {
                                                    let r_len = (f.payload.len() + 12) as u64;
                                                    if sess.send_bounded(f).await.is_ok() {
                                                        node.shared.telemetry.record_screen_tx(r_len);
                                                    }
                                                }
                                                continue;
                                            }
                                        }
                                    } else {
                                        sf
                                    };
                                    let present_frame = if codec_tag == tetherly_core::SCREEN_COMPRESS_TILE_GRID {
                                        let node_dec = node.clone_handle();
                                        let (need_recovery, frame_opt, nack_opt) =
                                            match tokio::task::spawn_blocking(move || {
                                                let node = node_dec;
                                            match present_frame.decode_tile_grid() {
                                                Ok((_tile_size, total_tiles, dirty_tiles)) => {
                                                    let mut canvas_guard = node.shared.screen_receiver_canvas.write().unwrap();
                                                    match canvas_guard.as_mut() {
                                                        Some(canvas) => {
                                                            let mut apply_ok = true;
                                                            let mut failed_tile_idx: Option<u16> = None;
                                                            let count = dirty_tiles.len() as u64;
                                                            let bpp = canvas.format.bpp();
                                                            let present_cfg = *node.shared.screen_tile_present_config.read().unwrap();
                                                            let mut back_opt = if present_cfg.enabled {
                                                                let expected_len = (canvas.rect.w as usize) * (canvas.rect.h as usize) * bpp;
                                                                let mut bg = node.shared.screen_receiver_back_buffer.write().unwrap();
                                                                if bg.is_none()
                                                                    || bg.as_ref().map(|b| b.rect != canvas.rect || b.bytes.len() != expected_len).unwrap_or(true)
                                                                {
                                                                    *bg = Some(canvas.clone());
                                                                }
                                                                Some(bg)
                                                            } else {
                                                                None
                                                            };
                                                            for tile in dirty_tiles {
                                                                let raw_len = (tile.w as usize) * (tile.h as usize) * bpp;
                                                                let raw_data = if tile.data.len() == raw_len {
                                                                    tile.data
                                                                } else {
                                                                    let subcodec = if !tile.data.is_empty() { tile.data[0] } else { 0 };
                                                                    if subcodec == tetherly_core::TILE_SUBCODEC_SOLID
                                                                        || subcodec == tetherly_core::TILE_SUBCODEC_BILEVEL
                                                                        || subcodec == tetherly_core::TILE_SUBCODEC_PALETTE16
                                                                    {
                                                                        match tetherly_core::decompress_tile_palette(subcodec, &tile.data, tile.w, tile.h, raw_len) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(_) => {
                                                                                match node.shared.screen_codec.decompress_frame(
                                                                                    &tile.data,
                                                                                    tile.w,
                                                                                    tile.h,
                                                                                    raw_len,
                                                                                ) {
                                                                                    Ok(decomp) => decomp,
                                                                                    Err(e) => {
                                                                                        tracing::warn!(%e, "tile patch decompress failed");
                                                                                        failed_tile_idx = Some(tile.index);
                                                                                        apply_ok = false;
                                                                                        break;
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    } else if subcodec == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD {
                                                                        match tetherly_core::decompress_tile_predictive(
                                                                            &tile.data,
                                                                            tile.w,
                                                                            tile.h,
                                                                            raw_len,
                                                                            node.shared.screen_codec.as_ref(),
                                                                        ) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(e) => {
                                                                                tracing::warn!(%e, "tile predictive decompress failed");
                                                                                failed_tile_idx = Some(tile.index);
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        }
                                                                    } else if subcodec == tetherly_core::TILE_SUBCODEC_LOD {
                                                                        match tetherly_core::decompress_tile_lod(
                                                                            &tile.data,
                                                                            tile.w,
                                                                            tile.h,
                                                                            raw_len,
                                                                            node.shared.screen_codec.as_ref(),
                                                                        ) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(e) => {
                                                                                tracing::warn!(%e, "tile lod decompress failed");
                                                                                failed_tile_idx = Some(tile.index);
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        }
                                                                    } else if subcodec == tetherly_core::TILE_SUBCODEC_MOTION {
                                                                        match tetherly_core::decompress_tile_motion(
                                                                            &tile.data,
                                                                            tile.x,
                                                                            tile.y,
                                                                            tile.w,
                                                                            tile.h,
                                                                            canvas,
                                                                        ) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(e) => {
                                                                                tracing::warn!(%e, "tile motion decompress failed");
                                                                                failed_tile_idx = Some(tile.index);
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        }
                                                                    } else {
                                                                        match node.shared.screen_codec.decompress_frame(
                                                                            &tile.data,
                                                                            tile.w,
                                                                            tile.h,
                                                                            raw_len,
                                                                        ) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(e) => {
                                                                                tracing::warn!(%e, "tile patch decompress failed");
                                                                                failed_tile_idx = Some(tile.index);
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        }
                                                                    }
                                                                };
                                                                let raw_tile = tetherly_core::DirtyTile {
                                                                    data: raw_data,
                                                                    ..tile
                                                                };
                                                                let res = if let Some(ref mut bg) = back_opt {
                                                                    bg.as_mut().unwrap().apply_dirty_tile(&raw_tile)
                                                                } else {
                                                                    canvas.apply_dirty_tile(&raw_tile)
                                                                };
                                                                if let Err(e) = res {
                                                                    tracing::warn!(%e, "apply_dirty_tile failed; requesting keyframe recovery");
                                                                    failed_tile_idx = Some(tile.index);
                                                                    apply_ok = false;
                                                                    break;
                                                                }
                                                            }
                                                            if apply_ok {
                                                                node.shared.screen_tile_frames_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                node.shared.screen_tile_dirty_tiles_sent.fetch_add(count, std::sync::atomic::Ordering::Relaxed);
                                                                let skipped = (total_tiles as u64).saturating_sub(count);
                                                                node.shared.screen_tile_skipped_count.fetch_add(skipped, std::sync::atomic::Ordering::Relaxed);
                                                                if let Some(mut bg) = back_opt {
                                                                    let t0 = std::time::Instant::now();
                                                                    if present_cfg.tear_prevention && count > 1 {
                                                                        node.shared.screen_tile_present_torn_prevented.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                    }
                                                                    node.shared.screen_tile_present_committed_txs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                    node.shared.screen_tile_present_swapped_frames.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                    let swap_lat = t0.elapsed().as_micros().max(1) as u64;
                                                                    node.shared.screen_tile_present_total_latency_us.fetch_add(swap_lat, std::sync::atomic::Ordering::Relaxed);
                                                                    if let Some(back) = bg.as_mut() {
                                                                        back.seq = present_frame.seq;
                                                                        canvas.bytes.copy_from_slice(&back.bytes);
                                                                    }
                                                                }
                                                                canvas.seq = present_frame.seq;
                                                                let updated = canvas.clone();
                                                                let svc_enabled = node.shared.screen_svc_config.read().unwrap().is_enabled();
                                                                if svc_enabled {
                                                                    *node.shared.screen_receiver_t0_canvas.write().unwrap() = Some(updated.clone());
                                                                }
                                                                (false, Some(updated), None)
                                                            } else {
                                                                let nack_cfg = *node.shared.screen_tile_nack_config.read().unwrap();
                                                                if nack_cfg.enabled {
                                                                    let tidx = failed_tile_idx.unwrap_or(0);
                                                                    node.shared.screen_tile_nack_requests_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                    node.shared.screen_tile_nack_degraded_commits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                    if let Some(mut bg) = back_opt {
                                                                        if let Some(back) = bg.as_mut() {
                                                                            back.seq = present_frame.seq;
                                                                            canvas.bytes.copy_from_slice(&back.bytes);
                                                                        }
                                                                    }
                                                                    canvas.seq = present_frame.seq;
                                                                    let updated = canvas.clone();
                                                                    let svc_enabled = node.shared.screen_svc_config.read().unwrap().is_enabled();
                                                                    if svc_enabled {
                                                                        *node.shared.screen_receiver_t0_canvas.write().unwrap() = Some(updated.clone());
                                                                    }
                                                                    (false, Some(updated), Some((present_frame.seq as u32, tidx)))
                                                                } else {
                                                                    (true, None, None)
                                                                }
                                                            }
                                                        }
                                                        None => {
                                                            tracing::warn!("received tile grid frame before base keyframe; requesting keyframe recovery");
                                                            (true, None, None)
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    tracing::warn!(%e, "decode_tile_grid failed; requesting keyframe recovery");
                                                    (true, None, None)
                                                }
                                            }
                                        })
                                        .await
                                        {
                                            Ok(res) => res,
                                            Err(join) => {
                                                tracing::warn!(%join, "tile grid decode task failed; closing viewer");
                                                close_reason = "decode_task_error";
                                                break;
                                            }
                                        };
                                        if let Some((s, tidx)) = nack_opt {
                                            let nack = ControlMsg::TileNackRequest {
                                                seq: s,
                                                tile_index: tidx,
                                                retry_count: 1,
                                            };
                                            if let Ok(f) = nack.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(r_len);
                                                }
                                            }
                                        }
                                        if need_recovery {
                                            let req = ControlMsg::KeyframeRequest;
                                            if let Ok(f) = req.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(r_len);
                                                }
                                            }
                                            continue;
                                        }
                                        frame_opt.unwrap()
                                    } else if codec_tag == tetherly_core::SCREEN_COMPRESS_TILE_BATCH {
                                        let node_dec = node.clone_handle();
                                        let (need_recovery, frame_opt) =
                                            match tokio::task::spawn_blocking(move || {
                                                let node = node_dec;
                                            match present_frame.decode_tile_batch() {
                                                Ok((batch_id, chunk_index, total_chunks, _tile_size, _total_tiles, dirty_tiles)) => {
                                                    let mut canvas_guard = node.shared.screen_receiver_canvas.write().unwrap();
                                                    match canvas_guard.as_mut() {
                                                        Some(canvas) => {
                                                            let bpp = canvas.format.bpp();
                                                            let expected_len = (canvas.rect.w as usize) * (canvas.rect.h as usize) * bpp;
                                                            let mut bg = node.shared.screen_receiver_back_buffer.write().unwrap();
                                                            if bg.is_none()
                                                                || bg.as_ref().map(|b| b.rect != canvas.rect || b.bytes.len() != expected_len).unwrap_or(true)
                                                            {
                                                                *bg = Some(canvas.clone());
                                                            }

                                                            let mut apply_ok = true;
                                                            for tile in dirty_tiles {
                                                                let raw_len = (tile.w as usize) * (tile.h as usize) * bpp;
                                                                let raw_data = if tile.data.len() == raw_len {
                                                                    tile.data
                                                                } else {
                                                                    let subcodec = if !tile.data.is_empty() { tile.data[0] } else { 0 };
                                                                    if subcodec == tetherly_core::TILE_SUBCODEC_SOLID
                                                                        || subcodec == tetherly_core::TILE_SUBCODEC_BILEVEL
                                                                        || subcodec == tetherly_core::TILE_SUBCODEC_PALETTE16
                                                                    {
                                                                        match tetherly_core::decompress_tile_palette(subcodec, &tile.data, tile.w, tile.h, raw_len) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(_) => {
                                                                                match node.shared.screen_codec.decompress_frame(
                                                                                    &tile.data,
                                                                                    tile.w,
                                                                                    tile.h,
                                                                                    raw_len,
                                                                                ) {
                                                                                    Ok(decomp) => decomp,
                                                                                    Err(e) => {
                                                                                        tracing::warn!(%e, "tile batch patch decompress failed");
                                                                                        apply_ok = false;
                                                                                        break;
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    } else if subcodec == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD {
                                                                        match tetherly_core::decompress_tile_predictive(
                                                                            &tile.data,
                                                                            tile.w,
                                                                            tile.h,
                                                                            raw_len,
                                                                            node.shared.screen_codec.as_ref(),
                                                                        ) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(e) => {
                                                                                tracing::warn!(%e, "tile batch predictive decompress failed");
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        }
                                                                    } else if subcodec == tetherly_core::TILE_SUBCODEC_LOD {
                                                                        match tetherly_core::decompress_tile_lod(
                                                                            &tile.data,
                                                                            tile.w,
                                                                            tile.h,
                                                                            raw_len,
                                                                            node.shared.screen_codec.as_ref(),
                                                                        ) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(e) => {
                                                                                tracing::warn!(%e, "tile batch lod decompress failed");
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        }
                                                                    } else if subcodec == tetherly_core::TILE_SUBCODEC_MOTION {
                                                                        match tetherly_core::decompress_tile_motion(
                                                                            &tile.data,
                                                                            tile.x,
                                                                            tile.y,
                                                                            tile.w,
                                                                            tile.h,
                                                                            canvas,
                                                                        ) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(e) => {
                                                                                tracing::warn!(%e, "tile batch motion decompress failed");
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        }
                                                                    } else {
                                                                        match node.shared.screen_codec.decompress_frame(
                                                                            &tile.data,
                                                                            tile.w,
                                                                            tile.h,
                                                                            raw_len,
                                                                        ) {
                                                                            Ok(decomp) => decomp,
                                                                            Err(e) => {
                                                                                tracing::warn!(%e, "tile batch decompress failed");
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        }
                                                                    }
                                                                };
                                                                let raw_tile = tetherly_core::DirtyTile {
                                                                    data: raw_data,
                                                                    ..tile
                                                                };
                                                                if let Err(e) = bg.as_mut().unwrap().apply_dirty_tile(&raw_tile) {
                                                                    tracing::warn!(%e, "batch apply_dirty_tile failed");
                                                                    apply_ok = false;
                                                                    break;
                                                                }
                                                            }

                                                            if !apply_ok {
                                                                (true, None)
                                                            } else {
                                                                let mut rx_state_guard = node.shared.screen_tile_batch_receiver_state.lock().unwrap();
                                                                let state = rx_state_guard.get_or_insert_with(|| TileBatchReceiverState {
                                                                    batch_id,
                                                                    total_chunks,
                                                                    chunks_received: std::collections::BTreeSet::new(),
                                                                });
                                                                if state.batch_id != batch_id {
                                                                    *state = TileBatchReceiverState {
                                                                        batch_id,
                                                                        total_chunks,
                                                                        chunks_received: std::collections::BTreeSet::new(),
                                                                    };
                                                                }
                                                                state.chunks_received.insert(chunk_index);
                                                                let all_done = state.chunks_received.len() >= (total_chunks as usize);
                                                                if all_done {
                                                                    *rx_state_guard = None;
                                                                    if let Some(back) = bg.as_mut() {
                                                                        back.seq = present_frame.seq;
                                                                        canvas.bytes.copy_from_slice(&back.bytes);
                                                                    }
                                                                    canvas.seq = present_frame.seq;
                                                                    let updated = canvas.clone();
                                                                    let svc_enabled = node.shared.screen_svc_config.read().unwrap().is_enabled();
                                                                    if svc_enabled {
                                                                        *node.shared.screen_receiver_t0_canvas.write().unwrap() = Some(updated.clone());
                                                                    }
                                                                    (false, Some(updated))
                                                                } else {
                                                                    (false, None)
                                                                }
                                                            }
                                                        }
                                                        None => {
                                                            tracing::warn!("received tile batch chunk before base keyframe; requesting keyframe recovery");
                                                            (true, None)
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    tracing::warn!(%e, "decode_tile_batch failed; requesting keyframe recovery");
                                                    (true, None)
                                                }
                                            }
                                        })
                                        .await
                                        {
                                            Ok(res) => res,
                                            Err(join) => {
                                                tracing::warn!(%join, "tile batch decode task failed; closing viewer");
                                                close_reason = "decode_task_error";
                                                break;
                                            }
                                        };
                                        if need_recovery {
                                            let req = ControlMsg::KeyframeRequest;
                                            if let Ok(f) = req.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(r_len);
                                                }
                                            }
                                            continue;
                                        }
                                        match frame_opt {
                                            Some(frame) => frame,
                                            None => continue,
                                        }
                                    } else if codec_tag == tetherly_core::SCREEN_COMPRESS_TILE_CACHE {
                                        let node_dec = node.clone_handle();
                                        let (need_recovery, frame_opt) =
                                            match tokio::task::spawn_blocking(move || {
                                                let node = node_dec;
                                            match present_frame.decode_tile_cache() {
                                                Ok((_tile_size, _total_tiles, entries)) => {
                                                    let mut canvas_guard = node.shared.screen_receiver_canvas.write().unwrap();
                                                    match canvas_guard.as_mut() {
                                                        Some(canvas) => {
                                                            let mut apply_ok = true;
                                                            let present_cfg = *node.shared.screen_tile_present_config.read().unwrap();
                                                            let mut back_opt = if present_cfg.enabled {
                                                                let bpp = canvas.format.bpp();
                                                                let expected_len = (canvas.rect.w as usize) * (canvas.rect.h as usize) * bpp;
                                                                let mut bg = node.shared.screen_receiver_back_buffer.write().unwrap();
                                                                if bg.is_none()
                                                                    || bg.as_ref().map(|b| b.rect != canvas.rect || b.bytes.len() != expected_len).unwrap_or(true)
                                                                {
                                                                    *bg = Some(canvas.clone());
                                                                }
                                                                Some(bg)
                                                            } else {
                                                                None
                                                            };
                                                            let tile_cache_max_entries = node
                                                                .shared
                                                                .screen_tile_cache_config
                                                                .read()
                                                                .unwrap()
                                                                .max_entries
                                                                .min(tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES);
                                                            let mut rx_guard = node.shared.screen_tile_cache_receiver.lock().unwrap();
                                                            for entry in &entries {
                                                                if entry.cache_hit {
                                                                    let id = entry.cache_id as usize;
                                                                    if id < (tile_cache_max_entries as usize) && id < rx_guard.len() {
                                                                        if let Some(cached_data) = &rx_guard[id] {
                                                                            let res = if let Some(ref mut bg) = back_opt {
                                                                                bg.as_mut().unwrap().apply_cached_tile(entry.x, entry.y, entry.w, entry.h, cached_data)
                                                                            } else {
                                                                                canvas.apply_cached_tile(entry.x, entry.y, entry.w, entry.h, cached_data)
                                                                            };
                                                                            if let Err(e) = res {
                                                                                tracing::warn!(%e, "apply_cached_tile hit failed; requesting keyframe recovery");
                                                                                apply_ok = false;
                                                                                break;
                                                                            }
                                                                        } else {
                                                                            tracing::warn!(cache_id = entry.cache_id, "tile cache hit missing in receiver dictionary; requesting keyframe recovery");
                                                                            apply_ok = false;
                                                                            break;
                                                                        }
                                                                    } else {
                                                                        tracing::warn!(cache_id = entry.cache_id, max_entries = tile_cache_max_entries, "tile cache id exceeds dictionary size; requesting keyframe recovery");
                                                                        apply_ok = false;
                                                                        break;
                                                                    }
                                                                } else {
                                                                    if entry.cache_id >= tile_cache_max_entries {
                                                                        tracing::warn!(
                                                                            cache_id = entry.cache_id,
                                                                            max_entries = tile_cache_max_entries,
                                                                            "tile cache id exceeds max entries; requesting keyframe recovery"
                                                                        );
                                                                        apply_ok = false;
                                                                        break;
                                                                    }
                                                                    let bpp = canvas.format.bpp();
                                                                    let raw_len = (entry.w as usize) * (entry.h as usize) * bpp;
                                                                    let raw_data = if entry.data.len() == raw_len {
                                                                        entry.data.clone()
                                                                    } else {
                                                                        let subcodec = if !entry.data.is_empty() { entry.data[0] } else { 0 };
                                                                        if subcodec == tetherly_core::TILE_SUBCODEC_SOLID
                                                                            || subcodec == tetherly_core::TILE_SUBCODEC_BILEVEL
                                                                            || subcodec == tetherly_core::TILE_SUBCODEC_PALETTE16
                                                                        {
                                                                            match tetherly_core::decompress_tile_palette(subcodec, &entry.data, entry.w, entry.h, raw_len) {
                                                                                Ok(decomp) => decomp,
                                                                                Err(_) => {
                                                                                    match node.shared.screen_codec.decompress_frame(
                                                                                        &entry.data,
                                                                                        entry.w,
                                                                                        entry.h,
                                                                                        raw_len,
                                                                                    ) {
                                                                                        Ok(decomp) => decomp,
                                                                                        Err(e) => {
                                                                                            tracing::warn!(%e, "tile cache patch decompress failed");
                                                                                            apply_ok = false;
                                                                                            break;
                                                                                        }
                                                                                    }
                                                                                }
                                                                            }
                                                                        } else if subcodec == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD {
                                                                            match tetherly_core::decompress_tile_predictive(
                                                                                &entry.data,
                                                                                entry.w,
                                                                                entry.h,
                                                                                raw_len,
                                                                                node.shared.screen_codec.as_ref(),
                                                                            ) {
                                                                                Ok(decomp) => decomp,
                                                                                Err(e) => {
                                                                                    tracing::warn!(%e, "tile cache predictive decompress failed");
                                                                                    apply_ok = false;
                                                                                    break;
                                                                                }
                                                                            }
                                                                        } else if subcodec == tetherly_core::TILE_SUBCODEC_LOD {
                                                                            match tetherly_core::decompress_tile_lod(
                                                                                &entry.data,
                                                                                entry.w,
                                                                                entry.h,
                                                                                raw_len,
                                                                                node.shared.screen_codec.as_ref(),
                                                                            ) {
                                                                                Ok(decomp) => decomp,
                                                                                Err(e) => {
                                                                                    tracing::warn!(%e, "tile cache lod decompress failed");
                                                                                    apply_ok = false;
                                                                                    break;
                                                                                }
                                                                            }
                                                                        } else if subcodec == tetherly_core::TILE_SUBCODEC_MOTION {
                                                                            match tetherly_core::decompress_tile_motion(
                                                                                &entry.data,
                                                                                entry.x,
                                                                                entry.y,
                                                                                entry.w,
                                                                                entry.h,
                                                                                canvas,
                                                                            ) {
                                                                                Ok(decomp) => decomp,
                                                                                Err(e) => {
                                                                                    tracing::warn!(%e, "tile cache motion decompress failed");
                                                                                    apply_ok = false;
                                                                                    break;
                                                                                }
                                                                            }
                                                                        } else {
                                                                            match node.shared.screen_codec.decompress_frame(
                                                                                &entry.data,
                                                                                entry.w,
                                                                                entry.h,
                                                                                raw_len,
                                                                            ) {
                                                                                Ok(decomp) => decomp,
                                                                                Err(e) => {
                                                                                    tracing::warn!(%e, "tile cache patch decompress failed");
                                                                                    apply_ok = false;
                                                                                    break;
                                                                                }
                                                                            }
                                                                        }
                                                                    };
                                                                    if !Node::insert_receiver_tile_cache(
                                                                        &mut rx_guard,
                                                                        entry.cache_id,
                                                                        tile_cache_max_entries,
                                                                        raw_data.clone(),
                                                                    ) {
                                                                        tracing::warn!(
                                                                            cache_id = entry.cache_id,
                                                                            max_entries = tile_cache_max_entries,
                                                                            "tile cache id exceeds max entries; requesting keyframe recovery"
                                                                        );
                                                                        apply_ok = false;
                                                                        break;
                                                                    }
                                                                    let res = if let Some(ref mut bg) = back_opt {
                                                                        bg.as_mut().unwrap().apply_cached_tile(entry.x, entry.y, entry.w, entry.h, &raw_data)
                                                                    } else {
                                                                        canvas.apply_cached_tile(entry.x, entry.y, entry.w, entry.h, &raw_data)
                                                                    };
                                                                    if let Err(e) = res {
                                                                        tracing::warn!(%e, "apply_cached_tile miss failed; requesting keyframe recovery");
                                                                        apply_ok = false;
                                                                        break;
                                                                    }
                                                                }
                                                            }
                                                            drop(rx_guard);
                                                            if apply_ok {
                                                                if let Some(mut bg) = back_opt {
                                                                    let t0 = std::time::Instant::now();
                                                                    if present_cfg.tear_prevention && entries.len() > 1 {
                                                                        node.shared.screen_tile_present_torn_prevented.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                    }
                                                                    node.shared.screen_tile_present_committed_txs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                    node.shared.screen_tile_present_swapped_frames.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                    let swap_lat = t0.elapsed().as_micros().max(1) as u64;
                                                                    node.shared.screen_tile_present_total_latency_us.fetch_add(swap_lat, std::sync::atomic::Ordering::Relaxed);
                                                                    if let Some(back) = bg.as_mut() {
                                                                        back.seq = present_frame.seq;
                                                                        canvas.bytes.copy_from_slice(&back.bytes);
                                                                    }
                                                                }
                                                                canvas.seq = present_frame.seq;
                                                                let updated = canvas.clone();
                                                                let svc_enabled = node.shared.screen_svc_config.read().unwrap().is_enabled();
                                                                if svc_enabled {
                                                                    *node.shared.screen_receiver_t0_canvas.write().unwrap() = Some(updated.clone());
                                                                }
                                                                (false, Some(updated))
                                                            } else {
                                                                (true, None)
                                                            }
                                                        }
                                                        None => {
                                                            tracing::warn!("received tile cache frame before base keyframe; requesting keyframe recovery");
                                                            (true, None)
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    tracing::warn!(%e, "decode_tile_cache failed; requesting keyframe recovery");
                                                    (true, None)
                                                }
                                            }
                                        })
                                        .await
                                        {
                                            Ok(res) => res,
                                            Err(join) => {
                                                tracing::warn!(%join, "tile cache decode task failed; closing viewer");
                                                close_reason = "decode_task_error";
                                                break;
                                            }
                                        };
                                        if need_recovery {
                                            let req = ControlMsg::KeyframeRequest;
                                            if let Ok(f) = req.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(r_len);
                                                }
                                            }
                                            continue;
                                        }
                                        frame_opt.unwrap()
                                    } else if codec_tag == tetherly_core::SCREEN_COMPRESS_MOTION_SCROLL {
                                        let node_dec = node.clone_handle();
                                        let (need_recovery, frame_opt) =
                                            match tokio::task::spawn_blocking(move || {
                                                let node = node_dec;
                                            match present_frame.decode_motion_scroll() {
                                                Ok((dx, dy, exposed_rect, compressed_patch)) => {
                                                    let patch_raw_len = (exposed_rect.width as usize) * (exposed_rect.height as usize) * 4;
                                                    let patch_res = node.shared.screen_codec.decompress_frame(
                                                        compressed_patch,
                                                        exposed_rect.width,
                                                        exposed_rect.height,
                                                        patch_raw_len,
                                                    );
                                                    match patch_res {
                                                        Ok(raw_patch_bytes) => {
                                                            let mut canvas_guard = node.shared.screen_receiver_canvas.write().unwrap();
                                                            match canvas_guard.as_mut() {
                                                                Some(canvas) => {
                                                                    canvas.scroll_canvas(dx, dy);
                                                                    if let Ok(patch_rect) = tetherly_core::ScreenRect::new(
                                                                        exposed_rect.x as i32,
                                                                        exposed_rect.y as i32,
                                                                        exposed_rect.width,
                                                                        exposed_rect.height,
                                                                    ) {
                                                                        if let Ok(patch_frame) = ScreenFrame::raw(
                                                                            present_frame.seq,
                                                                            patch_rect,
                                                                            canvas.format,
                                                                            raw_patch_bytes,
                                                                        ) {
                                                                            if let Ok(()) = canvas.apply_sub_rect(&patch_frame) {
                                                                                node.shared.screen_motion_frames_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                                canvas.seq = present_frame.seq;
                                                                                let updated = canvas.clone();
                                                                                let svc_enabled = node.shared.screen_svc_config.read().unwrap().is_enabled();
                                                                                if svc_enabled {
                                                                                    *node.shared.screen_receiver_t0_canvas.write().unwrap() = Some(updated.clone());
                                                                                }
                                                                                (false, Some(updated))
                                                                            } else {
                                                                                tracing::warn!("motion scroll patch apply failed; requesting keyframe recovery");
                                                                                (true, None)
                                                                            }
                                                                        } else {
                                                                            tracing::warn!("failed to construct motion patch frame");
                                                                            (true, None)
                                                                        }
                                                                    } else {
                                                                        tracing::warn!("invalid motion exposed rect");
                                                                        (true, None)
                                                                    }
                                                                }
                                                                None => {
                                                                    tracing::warn!("received motion scroll frame before base keyframe; requesting keyframe recovery");
                                                                    (true, None)
                                                                }
                                                            }
                                                        }
                                                        Err(e) => {
                                                            tracing::warn!(%e, "motion scroll patch decompress failed");
                                                            (true, None)
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    tracing::warn!(%e, "decode_motion_scroll failed; requesting keyframe recovery");
                                                    (true, None)
                                                }
                                            }
                                        })
                                        .await
                                        {
                                            Ok(res) => res,
                                            Err(join) => {
                                                tracing::warn!(%join, "motion scroll decode task failed; closing viewer");
                                                close_reason = "decode_task_error";
                                                break;
                                            }
                                        };
                                        if need_recovery {
                                            let req = ControlMsg::KeyframeRequest;
                                            if let Ok(f) = req.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(r_len);
                                                }
                                            }
                                            continue;
                                        }
                                        frame_opt.unwrap()
                                    } else if codec_tag == tetherly_core::SCREEN_COMPRESS_LTR {
                                        let (need_recovery, frame_opt) = {
                                            let mut ltr_guard = node.shared.screen_receiver_ltr_canvas.write().unwrap();
                                            match ltr_guard.as_mut() {
                                                Some(golden) => match golden.apply_sub_rect(&present_frame) {
                                                    Ok(()) => {
                                                        node.shared.screen_ltr_recoveries_completed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                        golden.seq = present_frame.seq;
                                                        let updated = golden.clone();
                                                        *node.shared.screen_receiver_canvas.write().unwrap() = Some(updated.clone());
                                                        (false, Some(updated))
                                                    }
                                                    Err(e) => {
                                                        tracing::warn!(%e, "LTR recovery patch blit failed; requesting keyframe recovery");
                                                        (true, None)
                                                    }
                                                },
                                                None => {
                                                    tracing::warn!("received LTR recovery frame before golden reference anchor; requesting keyframe recovery");
                                                    (true, None)
                                                }
                                            }
                                        };
                                        if need_recovery {
                                            let req = ControlMsg::KeyframeRequest;
                                            if let Ok(f) = req.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(r_len);
                                                }
                                            }
                                            continue;
                                        }
                                        frame_opt.unwrap()
                                    } else if codec_tag == tetherly_core::SCREEN_COMPRESS_SVC_T1 {
                                        let (need_recovery, frame_opt) = {
                                            let t0_guard = node.shared.screen_receiver_t0_canvas.read().unwrap();
                                            match t0_guard.as_ref() {
                                                Some(t0_base) => {
                                                    let mut display_canvas = t0_base.clone();
                                                    match display_canvas.apply_sub_rect(&present_frame) {
                                                        Ok(()) => {
                                                            node.shared.screen_svc_t1_frames_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                            display_canvas.seq = present_frame.seq;
                                                            *node.shared.screen_receiver_canvas.write().unwrap() = Some(display_canvas.clone());
                                                            (false, Some(display_canvas))
                                                        }
                                                        Err(e) => {
                                                            tracing::warn!(%e, "SVC T1 patch blit failed; requesting keyframe recovery");
                                                            (true, None)
                                                        }
                                                    }
                                                }
                                                None => {
                                                    let mut canvas_guard = node.shared.screen_receiver_canvas.write().unwrap();
                                                    match canvas_guard.as_mut() {
                                                        Some(canvas) => match canvas.apply_sub_rect(&present_frame) {
                                                            Ok(()) => {
                                                                node.shared.screen_svc_t1_frames_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                                canvas.seq = present_frame.seq;
                                                                (false, Some(canvas.clone()))
                                                            }
                                                            Err(e) => {
                                                                tracing::warn!(%e, "SVC T1 fallback blit failed; requesting keyframe recovery");
                                                                (true, None)
                                                            }
                                                        },
                                                        None => {
                                                            tracing::warn!("received SVC T1 frame before base keyframe; requesting keyframe recovery");
                                                            (true, None)
                                                        }
                                                    }
                                                }
                                            }
                                        };
                                        if need_recovery {
                                            let req = ControlMsg::KeyframeRequest;
                                            if let Ok(f) = req.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(r_len);
                                                }
                                            }
                                            continue;
                                        }
                                        frame_opt.unwrap()
                                    } else if codec_tag == tetherly_core::SCREEN_COMPRESS_DELTA {
                                        let (need_recovery, frame_opt) = {
                                            let mut canvas_guard = node.shared.screen_receiver_canvas.write().unwrap();
                                            match canvas_guard.as_mut() {
                                                Some(canvas) => match canvas.apply_sub_rect(&present_frame) {
                                                    Ok(()) => {
                                                        node.shared.screen_delta_frames_received.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                        canvas.seq = present_frame.seq;
                                                        let updated = canvas.clone();
                                                        let svc_enabled = node.shared.screen_svc_config.read().unwrap().is_enabled();
                                                        if svc_enabled {
                                                            *node.shared.screen_receiver_t0_canvas.write().unwrap() = Some(updated.clone());
                                                            node.shared.screen_svc_t0_frames_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                                        }
                                                        (false, Some(updated))
                                                    }
                                                    Err(e) => {
                                                        tracing::warn!(%e, "delta patch blit failed; requesting keyframe recovery");
                                                        (true, None)
                                                    }
                                                },
                                                None => {
                                                    tracing::warn!("received delta frame before base keyframe; requesting keyframe recovery");
                                                    (true, None)
                                                }
                                            }
                                        };
                                        if need_recovery {
                                            let req = ControlMsg::KeyframeRequest;
                                            if let Ok(f) = req.to_frame() {
                                                let r_len = (f.payload.len() + 12) as u64;
                                                if sess.send_bounded(f).await.is_ok() {
                                                    node.shared.telemetry.record_screen_tx(r_len);
                                                }
                                            }
                                            continue;
                                        }
                                        frame_opt.unwrap()
                                    } else {
                                        *node.shared.screen_receiver_canvas.write().unwrap() = Some(present_frame.clone());
                                        *node.shared.screen_receiver_back_buffer.write().unwrap() = Some(present_frame.clone());
                                        node.shared.screen_delta_keyframes_received.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        let svc_cfg = *node.shared.screen_svc_config.read().unwrap();
                                        if svc_cfg.is_enabled() {
                                            *node.shared.screen_receiver_t0_canvas.write().unwrap() = Some(present_frame.clone());
                                            node.shared.screen_svc_t0_frames_sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        let ltr_cfg = *node.shared.screen_ltr_config.read().unwrap();
                                        if ltr_cfg.enabled {
                                            let mut ltr_guard = node.shared.screen_receiver_ltr_canvas.write().unwrap();
                                            if ltr_guard.is_none() {
                                                *ltr_guard = Some(present_frame.clone());
                                                node.shared.screen_ltr_current_seq.store(present_frame.seq, std::sync::atomic::Ordering::Relaxed);
                                                node.shared.screen_ltr_anchors_established.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            }
                                        }
                                        present_frame
                                    };
                                    // ADR-110 / v2.24: Objective Visual Quality Metric sampling & distortion profiling
                                    node.shared.record_quality_metric(&present_frame);
                                    let is_gap = receiver.last_seq() != 0
                                        && present_frame.seq > receiver.last_seq() + 1;
                                    match receiver.apply(&present_frame) {
                                        Ok(acked) => {
                                            node.touch_remote_session_for_peer_throttled(
                                                peer_id.as_str(),
                                                &mut last_session_touch_ms,
                                                SESSION_ACTIVITY_TOUCH_INTERVAL_MS,
                                            );
                                            // The default sink is the
                                            // observer itself (shared
                                            // inner), so presenting once
                                            // updates the CI snapshot too.
                                            *node
                                                .shared
                                                .screen_rx_stats
                                                .lock()
                                                .expect("screen rx") =
                                                receiver.stats();
                                            *node
                                                .shared
                                                .screen_latency_stats
                                                .lock()
                                                .expect("latency stats") =
                                                receiver.latency_report();
                                            if is_gap
                                                && codec_tag
                                                    == tetherly_core::SCREEN_COMPRESS_H264
                                            {
                                                let req = ControlMsg::KeyframeRequest;
                                                if let Ok(f) = req.to_frame() {
                                                    let r_len = (f.payload.len() + 12) as u64;
                                                    if sess.send_bounded(f).await.is_ok() {
                                                        node.shared.telemetry.record_screen_tx(r_len);
                                                    }
                                                }
                                            }
                                            if let Some(seq) = acked {
                                                node.shared
                                                    .screen_last_rx_codec_tag
                                                    .store(codec_tag, std::sync::atomic::Ordering::Relaxed);
                                                let arrival_us = node.shared.clock.unix_us();
                                                receiver.push_playout(present_frame, arrival_us);
                                                while let ScreenPlayoutAction::Play(ready_frame) = receiver.pop_playout(arrival_us) {
                                                    node.present_and_record_frame(
                                                        ready_frame,
                                                        arrival_us,
                                                        codec_tag,
                                                        &mut first_frame_logged,
                                                    );
                                                }
                                                *node
                                                    .shared
                                                    .screen_playout_stats
                                                    .lock()
                                                    .expect("playout stats") =
                                                    receiver.playout_stats();

                                                let ack = ControlMsg::Ack { seq };
                                                if let Ok(f) = ack.to_frame() {
                                                    let a_len = (f.payload.len() + 12) as u64;
                                                    if sess.send_bounded(f).await.is_ok() {
                                                        node.shared.telemetry.record_screen_tx(a_len);
                                                    }
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            tracing::warn!(%e, "screen receiver rejected frame; closing viewer");
                                            node.set_screen_last_error(format!(
                                                "screen receiver rejected frame: {e}"
                                            ));
                                            close_reason = "receiver_error";
                                            break;
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::warn!(%e, "screen session recv ended; closing viewer");
                                if node.remote_session_active() && !*stop.borrow() {
                                    node.set_screen_last_error(format!(
                                        "screen channel 45720 disconnected: {e}"
                                    ));
                                }
                                close_reason = "recv_error";
                                break;
                            }
                        }
                    }
                }
            }
            node.teardown_screen_client_session(
                &peer_id,
                close_reason,
                my_client_gen,
                &mut receiver,
                audio_player,
            )
            .await;
        });
    }

    async fn teardown_screen_client_session<T: Send + 'static>(
        &self,
        peer_id: &DeviceId,
        close_reason: &str,
        my_client_gen: u64,
        receiver: &mut ScreenReceiver,
        audio_player: Option<T>,
    ) {
        receiver.on_peer_gone();
        let final_playout_stats = receiver.playout_stats();
        let final_cursor_stats = receiver.cursor_stats();
        let final_rx_stats = receiver.stats();
        tracing::info!(
            peer = %peer_id,
            reason = close_reason,
            frames_received = final_rx_stats.received,
            "screen viewer session closed"
        );
        let final_seq_trace = receiver.trace_pairs();
        let final_sync_stats = receiver.sync_stats();
        // Receiver state is session-owned too: a stale client must not
        // reset adaptive/privacy disclosure state for a replacement.
        let still_newest_client = {
            let _registration = self.shared.screen_registration.lock().await;
            let current = self
                .shared
                .screen_session_gen
                .load(std::sync::atomic::Ordering::SeqCst);
            if current == my_client_gen {
                *self
                    .shared
                    .screen_playout_stats
                    .lock()
                    .expect("playout stats") = final_playout_stats;
                *self
                    .shared
                    .screen_cursor_stats
                    .lock()
                    .expect("cursor stats") = final_cursor_stats;
                *self.shared.screen_rx_stats.lock().expect("screen rx") = final_rx_stats;
                *self.shared.screen_seq_trace.lock().expect("seq trace") = final_seq_trace;
                *self.shared.screen_sync_stats.lock().expect("sync stats") = final_sync_stats;
                *self.shared.screen_peer.lock().expect("screen_peer") = None;
                *self.shared.screen_ctl.lock().await = None;
                *self.shared.screen_client_out.lock().await = None;
                self.shared
                    .screen_privacy_enabled
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.shared
                    .screen_privacy_lock_input
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.shared
                    .screen_peer_recording
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.shared
                    .screen_peer_watermark_enforced
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                *self
                    .shared
                    .screen_remote_displays
                    .lock()
                    .expect("remote_displays") = None;
                true
            } else {
                false
            }
        };
        if let Some(player) = audio_player {
            let _ = tokio::task::spawn_blocking(move || {
                drop(player);
            })
            .await;
        }
        if still_newest_client {
            self.shared
                .screen_bitrate_applied
                .store(false, std::sync::atomic::Ordering::Relaxed);
            self.shared
                .screen_fps_applied
                .store(false, std::sync::atomic::Ordering::Relaxed);
            self.shared
                .screen_scale_applied
                .store(false, std::sync::atomic::Ordering::Relaxed);
            self.shared
                .screen_profile_applied
                .store(false, std::sync::atomic::Ordering::Relaxed);
            self.shared.screen_privacy_last_change_us.store(
                self.shared.clock.unix_us(),
                std::sync::atomic::Ordering::Relaxed,
            );
            self.shared.screen_sink.close();
            self.reset_screen_frame_buffers();
            let audio_st = self.shared.screen_audio();
            audio_st.frames_rx.store(0, Ordering::Relaxed);
            audio_st.frames_tx.store(0, Ordering::Relaxed);
            let _ = self.cleanup_stale_reverse_mirror_for_peer(peer_id, close_reason);
            self.emit(UiEvent::screen_state_changed("idle", false, None));
        }
    }

    pub(super) fn cleanup_stale_reverse_mirror_for_peer(
        &self,
        peer_id: &DeviceId,
        reason: &str,
    ) -> Option<String> {
        let peer_str = peer_id.to_string();
        let stale = {
            let mut guard = self.shared.remote_session.lock().expect("remote_session");
            let is_peer_mirror = guard.as_ref().is_some_and(|s| {
                s.state.peer_id == peer_str
                    && matches!(
                        s.state.direction,
                        tetherly_core::RemoteSessionDirection::PushMirror
                            | tetherly_core::RemoteSessionDirection::PullMirror
                    )
            });
            if is_peer_mirror {
                guard.take().map(|s| s.state)
            } else {
                None
            }
        };
        let m = stale?;
        *self.shared.remote_session_keymap.lock().expect("rs_keymap") = None;
        self.clear_reverse_mirror(Some(&m.session_id));
        self.reset_embedded_session_flags();
        self.close_remote_session_input();
        let alias = self
            .peer_alias(peer_id)
            .unwrap_or_else(|| m.peer_id.clone());
        let now_ms = self.shared.clock.unix_ms();
        self.emit(UiEvent::input_tunnel_session_closed(
            &m.session_id,
            &m.peer_id,
            &alias,
            reason,
            now_ms,
        ));
        Some(m.session_id)
    }

    /// Release large frame buffers and tile caches held between screen
    /// streaming / playback sessions so idle memory returns promptly.
    pub(super) fn reset_screen_frame_buffers(&self) {
        *self.shared.screen_sender_ltr_canvas.write().unwrap() = None;
        *self.shared.screen_receiver_ltr_canvas.write().unwrap() = None;
        *self.shared.screen_sender_t0_canvas.write().unwrap() = None;
        *self.shared.screen_receiver_t0_canvas.write().unwrap() = None;
        *self.shared.screen_sender_motion_canvas.write().unwrap() = None;
        *self.shared.screen_sender_tile_canvas.write().unwrap() = None;
        *self.shared.screen_receiver_canvas.write().unwrap() = None;
        *self.shared.screen_receiver_back_buffer.write().unwrap() = None;
        *self.shared.screen_metric_ref_frame.write().unwrap() = None;
        *self.shared.screen_prev_frame.lock().expect("prev frame") = None;
        *self.shared.screen_last_frame.lock().expect("last frame") = None;
        self.shared
            .screen_last_h264
            .lock()
            .expect("last_h264")
            .clear();
        *self
            .shared
            .screen_last_h264_idr
            .lock()
            .expect("last_h264_idr") = None;
        self.shared
            .screen_h264_discontinuity
            .store(false, std::sync::atomic::Ordering::Release);
        self.shared
            .screen_h264_consumer_last_ms
            .store(0, std::sync::atomic::Ordering::Release);
        self.shared
            .screen_last_rx_codec_tag
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.shared.screen_tile_cache_dict.lock().unwrap().clear();
        {
            let mut rx = self.shared.screen_tile_cache_receiver.lock().unwrap();
            Self::reset_receiver_tile_cache(&mut rx, 0);
        }
        self.shared
            .screen_tile_resend_buffer
            .write()
            .unwrap()
            .clear();
    }

    /// Grab one frame from the source and push it toward the visitor. Returns
    /// `true` only when a frame was queued (i.e. while streaming). Deterministic
    /// in CI via `MemoryScreenSource`; real capture is Manual-required.
    pub async fn screen_send_frame(&self) -> Result<bool, CoreError> {
        // Grab is the expensive step (DXGI map, adb pipe read): skip it
        // entirely unless a visitor is actually streaming. Reap stale in-flight
        // entries on every pump tick before grab() so static desktops never
        // stall congestion recovery.
        let now_us = self.shared.clock.unix_us();
        let (is_ready, stalled) = {
            let mut engine = self.shared.screen_engine.lock().expect("screen");
            if !engine.state().is_streaming() {
                return Ok(false);
            }
            let stalled = engine.reap_stale_in_flight(now_us);
            let ready = engine.is_pacing_ready(now_us);
            (ready, stalled)
        };
        if stalled {
            self.shared.screen_source.force_idr();
            if let Some(sel) = &self.shared.screen_encode_codec {
                sel.force_idr();
            }
            warn!(
                "screen in-flight stall detected (>2s without ack); reset in_flight and requested IDR"
            );
        }
        // ADR-083 / v1.97: Frame pacing check. Skip capture if pacing interval has not elapsed.
        if !is_ready {
            return Ok(false);
        }
        // ADR-078 / v1.92: the first frame of a stream picks the H.264 tier
        // from the viewer's measured bandwidth profile (the manual flag
        // wins when `screen_bitrate_auto` is off).
        if self.shared.screen_bitrate_auto
            && !self
                .shared
                .screen_bitrate_applied
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            if let Some(sel) = &self.shared.screen_encode_codec {
                let mbps = {
                    let peer = self.shared.screen_peer.lock().expect("screen_peer").clone();
                    peer.and_then(|p| {
                        self.shared
                            .bandwidth_profiles
                            .lock()
                            .expect("bandwidth_profiles")
                            .get(&p.to_string())
                            .map(|pr| pr.measured_mbps)
                    })
                };
                sel.set_bitrate_bps(crate::screen::screen_bitrate_from_profile(mbps));
            }
        }
        // ADR-083 / v1.97: the first frame of a stream also picks the target FPS tier
        // from the viewer's measured bandwidth profile when `screen_fps_auto` is on.
        if self.shared.screen_fps_auto
            && !self
                .shared
                .screen_fps_applied
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let mbps = {
                let peer = self.shared.screen_peer.lock().expect("screen_peer").clone();
                peer.and_then(|p| {
                    self.shared
                        .bandwidth_profiles
                        .lock()
                        .expect("bandwidth_profiles")
                        .get(&p.to_string())
                        .map(|pr| pr.measured_mbps)
                })
            };
            self.screen_set_fps(crate::screen::screen_fps_from_profile(mbps));
        }
        // ADR-084 / v1.98: the first frame of a stream also picks the target resolution scale tier
        // from the viewer's measured bandwidth profile when `screen_scale_auto` is on.
        if self.shared.screen_scale_auto
            && !self
                .shared
                .screen_scale_applied
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let mbps = {
                let peer = self.shared.screen_peer.lock().expect("screen_peer").clone();
                peer.and_then(|p| {
                    self.shared
                        .bandwidth_profiles
                        .lock()
                        .expect("bandwidth_profiles")
                        .get(&p.to_string())
                        .map(|pr| pr.measured_mbps)
                })
            };
            self.screen_set_scale_pct(crate::screen::screen_scale_from_profile(mbps));
        }
        // ADR-085 / v1.99: the first frame of a stream also picks the content profile
        // from the viewer's measured bandwidth profile when `screen_profile_auto` is on.
        if self.shared.screen_profile_auto
            && !self
                .shared
                .screen_profile_applied
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let mbps = {
                let peer = self.shared.screen_peer.lock().expect("screen_peer").clone();
                peer.and_then(|p| {
                    self.shared
                        .bandwidth_profiles
                        .lock()
                        .expect("bandwidth_profiles")
                        .get(&p.to_string())
                        .map(|pr| pr.measured_mbps)
                })
            };
            self.screen_set_profile(crate::screen::screen_profile_from_profile(mbps));
        }
        // Grab can block for a long time (adb pipe reads in particular), so
        // run it on the blocking pool with a hard timeout. On timeout, call
        // `interrupt` so a wedged device stream EOFs and unwinds instead of
        // stalling the pump forever.
        let source = Arc::clone(&self.shared.screen_source);
        let grab_task = source.clone();
        let frame_grab_us = self.shared.clock.unix_us();
        let grab = tokio::task::spawn_blocking(move || grab_task.grab());
        let frame = match tokio::time::timeout(SCREEN_GRAB_TIMEOUT, grab).await {
            Ok(Ok(Ok(inner))) => inner,
            Ok(Ok(Err(e))) => {
                self.set_screen_last_error(format!("screen capture failed: {e}"));
                return Err(e);
            }
            Ok(Err(join)) => {
                let err = CoreError::ScreenRefused(format!("screen grab task: {join}"));
                self.set_screen_last_error(format!("screen capture failed: {err}"));
                return Err(err);
            }
            Err(_) => {
                source.interrupt();
                let err = CoreError::ScreenRefused("screen grab timed out".into());
                self.set_screen_last_error(format!("screen capture failed: {err}"));
                return Err(err);
            }
        };
        let Some(frame) = frame else {
            return Ok(false);
        };
        if let Some(rect) = self.shared.screen_source.active_display_rect() {
            *self
                .shared
                .screen_active_display_rect
                .lock()
                .expect("active_display_rect") = Some(rect);
        }
        if let Ok(mut guard) = self.shared.screen_last_error.lock() {
            if guard
                .as_deref()
                .is_some_and(|m| m.starts_with("screen capture failed:"))
            {
                *guard = None;
            }
        }
        let full_w = frame.rect.w;
        let full_h = frame.rect.h;
        self.publish_screen_last_frame(frame.clone());

        // ADR-107 / v2.21: Dynamic Region-of-Interest (ROI) viewport cropping
        let mut frame = {
            let mut roi = *self.shared.screen_roi.read().unwrap();
            if roi.active {
                roi.sanitize(full_w, full_h);
                frame.crop_roi(&roi)?
            } else {
                frame
            }
        };

        // ADR-108 / v2.22: Adaptive Color Depth & Grayscale Economy Pipeline
        {
            let color_cfg = *self.shared.screen_color_mode.read().unwrap();
            if color_cfg.is_active() {
                frame.apply_color_mode(&color_cfg)?;
            }
        }

        // ADR-110 / v2.24: Objective Visual Quality Metric sampling & distortion profiling
        // and ADR-111 / v2.25: Autonomous Closed-Loop QoE Adaptation
        self.shared.record_quality_metric(&frame);

        // ADR-113 / v2.27: Long-Term Reference (LTR) Frame Anchoring
        let ltr_cfg = *self.shared.screen_ltr_config.read().unwrap();
        let ltr_sync_seq = if ltr_cfg.enabled && !frame.compressed() {
            let mut sender_ltr = self.shared.screen_sender_ltr_canvas.write().unwrap();
            let should_anchor = sender_ltr.is_none()
                || (ltr_cfg.auto_interval > 0
                    && frame.seq > 0
                    && frame.seq % (ltr_cfg.auto_interval as u64) == 0);
            if should_anchor {
                *sender_ltr = Some(frame.clone());
                self.shared
                    .screen_ltr_current_seq
                    .store(frame.seq, std::sync::atomic::Ordering::Relaxed);
                self.shared
                    .screen_ltr_anchors_established
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Some(frame.seq)
            } else {
                None
            }
        } else {
            None
        };

        // ADR-114 / v2.28: Screen Streaming 2-Layer Temporal Scalability (SVC-T) Graceful Degradation
        let svc_cfg = *self.shared.screen_svc_config.read().unwrap();
        if svc_cfg.is_enabled() && (frame.seq % 2 != 0) && svc_cfg.should_drop_t1() {
            self.shared
                .screen_svc_t1_frames_dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let raw_bytes =
                (frame.rect.w as u64) * (frame.rect.h as u64) * (frame.format.bpp() as u64);
            self.shared
                .screen_svc_saved_bytes
                .fetch_add(raw_bytes, std::sync::atomic::Ordering::Relaxed);
            return Ok(false);
        }

        // ADR-123 / v2.37: When tile saliency tiering is enabled, per-tile priority scheduling and
        // background dropping protects interactive critical tiles without dropping whole frames.
        let saliency_cfg = *self.shared.screen_tile_saliency_config.read().unwrap();
        // ADR-124 / v2.38: Dynamic multi-resolution Level-of-Detail downsampling under congestion.
        let lod_cfg = *self.shared.screen_tile_lod_config.read().unwrap();

        // §218-d: run the full encode pipeline on the blocking pool — inline
        // on a runtime worker it starves every other task scheduled there
        // (the input chain included) whenever a frame is heavy: the §218
        // mouse/keyboard-lag root cause.
        let shared = Arc::clone(&self.shared);
        let outbound = tokio::task::spawn_blocking(move || {
            Self::encode_pump_outbound(
                &shared,
                frame,
                frame_grab_us,
                svc_cfg,
                saliency_cfg,
                lod_cfg,
                ltr_cfg,
            )
        })
        .await
        .map_err(|join| CoreError::ScreenRefused(format!("screen encode task: {join}")))??;
        let Some(outbound) = outbound else {
            // Congestion drop / SVC T1 drop / squelch suppression inside the
            // encode stages — the pump's early-exit paths.
            return Ok(false);
        };
        self.shared
            .screen_interval
            .lock()
            .expect("interval")
            .record();
        self.send_screen_frames(outbound).await?;
        if let Some(seq) = ltr_sync_seq {
            let sync_msg = ControlMsg::LtrAnchorSync { ltr_seq: seq };
            let _ = self.send_screen_control(sync_msg).await;
        }
        Ok(true)
    }

    /// §218-d: the pump's full encode pipeline, extracted verbatim from
    /// `screen_send_frame` so it can run on `spawn_blocking`. Pure CPU over
    /// std-synced `Shared` state; no `.await`, no `AsyncMutex`. Returns
    /// `None` for the pump's early-exit paths (congestion drop, SVC T1
    /// drop, squelch suppression) and otherwise the drained outbound
    /// frames. Tile-resend bookkeeping stays internal (same lock scope).
    fn encode_pump_outbound(
        shared: &Arc<Shared>,
        frame: ScreenFrame,
        frame_grab_us: u64,
        svc_cfg: tetherly_core::ScreenSvcConfig,
        saliency_cfg: tetherly_core::ScreenTileSaliencyConfig,
        lod_cfg: tetherly_core::ScreenTileLodConfig,
        ltr_cfg: tetherly_core::ScreenLtrConfig,
    ) -> Result<Option<Vec<ScreenFrame>>, CoreError> {
        // §218-d: encode-path observability — record which pool executes
        // the heavy pump stages. The invariant is "never a runtime worker".
        // Executing means we are on the blocking pool by tokio's
        // spawn_blocking contract (see the FEC site note).
        Self::record_encode_thread("pump", &shared.screen_encode_thread);
        let now_us = shared.clock.unix_us();
        let (stalled, is_congested) = {
            let mut engine = shared.screen_engine.lock().expect("screen");
            let stalled = engine.reap_stale_in_flight(now_us);
            // Congestion control / adaptive backpressure (ADR-080 / ADR-082):
            // When link is congested (in_flight >= 8 or RTT >= 250ms), drop non-initial frames
            // to eliminate bufferbloat and socket stall while maintaining presentation continuity.
            // On drop, AIMD multiplicative decrease cuts bitrate by 20% and arms an immediate IDR.
            if engine.is_congested()
                && engine.stats().sent > 0
                && !saliency_cfg.enabled
                && !lod_cfg.enabled
            {
                if svc_cfg.is_enabled() && (frame.seq % 2 != 0) {
                    shared
                        .screen_svc_t1_frames_dropped
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let raw_bytes =
                        (frame.rect.w as u64) * (frame.rect.h as u64) * (frame.format.bpp() as u64);
                    shared
                        .screen_svc_saved_bytes
                        .fetch_add(raw_bytes, std::sync::atomic::Ordering::Relaxed);
                    return Ok(None);
                }
                engine.record_drop_with_time(now_us);
                engine.consume_pacing(frame_grab_us);
                let new_rate = engine.bitrate_bps();
                let new_fps = engine.fps_target();
                let new_scale = engine.scale_pct();
                let in_flight_cnt = engine.in_flight_count();
                let rtt_latest = engine.stats().rtt_latest_us;
                let health_str = engine.network_health().as_str();
                drop(engine);
                if stalled {
                    warn!(
                        "screen in-flight stall detected (>2s without ack); reset in_flight and requested IDR"
                    );
                }
                shared.screen_source.force_idr();
                if let Some(sel) = &shared.screen_encode_codec {
                    sel.force_idr();
                    sel.set_bitrate_bps(new_rate);
                    sel.set_fps(new_fps);
                    sel.set_scale_pct(new_scale);
                }
                shared.screen_source.set_bitrate_bps(new_rate);
                shared.screen_source.set_fps(new_fps);
                shared.screen_source.set_scale_pct(new_scale);
                warn!(
                    in_flight = in_flight_cnt,
                    rtt_latest = ?rtt_latest,
                    bitrate_bps = new_rate,
                    fps_target = new_fps,
                    scale_pct = new_scale,
                    health = %health_str,
                    "screen channel congested; dropping non-initial capture frame; flagged IDR and adapted 4D matrix"
                );
                return Ok(None);
            }
            (stalled, engine.is_congested())
        };
        if stalled {
            shared.screen_source.force_idr();
            if let Some(sel) = &shared.screen_encode_codec {
                sel.force_idr();
            }
            warn!(
                "screen in-flight stall detected (>2s without ack); reset in_flight and requested IDR"
            );
        }

        // ADR-089 Screen Damage Detection & Adaptive Squelch:
        // Defer committing `screen_prev_frame` until squelch & wire-budget checks succeed.
        let (is_dirty, dirty_ratio, bounding_rect, need_prev_update) = {
            let prev_guard = shared.screen_prev_frame.lock().expect("prev frame");
            let mut tracker = shared.screen_damage_tracker.lock().expect("damage tracker");
            let (width, height) = (frame.rect.w as u32, frame.rect.h as u32);
            let (report, need_update) = match &*prev_guard {
                None => (tracker.evaluate_hint(true, width, height), true),
                Some(prev_bytes) => {
                    let is_diff = prev_bytes != &frame.bytes;
                    if !is_diff {
                        (tracker.evaluate_hint(false, width, height), false)
                    } else if !frame.compressed() {
                        (
                            tracker.evaluate_rgba(prev_bytes, &frame.bytes, width, height),
                            true,
                        )
                    } else {
                        (tracker.evaluate_hint(true, width, height), true)
                    }
                }
            };
            (
                !report.is_static,
                report.dirty_ratio,
                report.bounding_rect,
                need_update,
            )
        };
        let pending_prev_bytes = need_prev_update.then(|| frame.bytes.clone());

        // ADR-112 / v2.26: Screen Streaming Progressive Intra-Refresh (PIR) Anti-Burst Pipeline
        let pir_cfg = *shared.screen_pir_config.read().unwrap();
        let is_pir_active = match pir_cfg.mode {
            tetherly_core::ScreenPirMode::Disabled => false,
            tetherly_core::ScreenPirMode::Continuous => true,
            tetherly_core::ScreenPirMode::OnDemand => shared
                .screen_pir_active_sweep
                .load(std::sync::atomic::Ordering::Relaxed),
        };

        // ADR-113 / v2.27: Screen Streaming LTR Recovery Pipeline
        let is_ltr_recovery = ltr_cfg.enabled
            && shared
                .screen_ltr_recovery_pending
                .swap(false, std::sync::atomic::Ordering::SeqCst);

        // ADR-115 / v2.29: 2D Motion Vector Estimation & Scroll Acceleration Pipeline
        let motion_cfg = *shared.screen_motion_config.read().unwrap();
        let motion_frame_opt = if motion_cfg.enabled && !frame.compressed() {
            let prev_opt = shared.screen_sender_motion_canvas.read().unwrap().clone();
            let mut encoded_motion = None;
            if let Some(prev) = prev_opt {
                if prev.rect.w == frame.rect.w
                    && prev.rect.h == frame.rect.h
                    && prev.format == frame.format
                {
                    if let Some(mv) = tetherly_core::estimate_scroll_motion(
                        &prev,
                        &frame,
                        motion_cfg.max_displacement,
                        tetherly_core::SCREEN_MOTION_MIN_MATCH_RATIO,
                    ) {
                        if mv.dx != 0 || mv.dy != 0 {
                            if let Some(exposed_rect) = tetherly_core::compute_exposed_strip(
                                frame.rect.w,
                                frame.rect.h,
                                mv.dx,
                                mv.dy,
                            ) {
                                if let Ok(patch) = frame.extract_sub_rect(
                                    exposed_rect.x,
                                    exposed_rect.y,
                                    exposed_rect.width,
                                    exposed_rect.height,
                                ) {
                                    if let Ok(compressed) = shared.screen_codec.compress_frame(
                                        &patch.bytes,
                                        patch.rect.w,
                                        patch.rect.h,
                                    ) {
                                        let full_raw_bytes = (frame.rect.w as u64)
                                            * (frame.rect.h as u64)
                                            * (frame.format.bpp() as u64);
                                        let encoded_bytes = (compressed.len() + 12) as u64;
                                        if full_raw_bytes > encoded_bytes {
                                            shared.screen_motion_saved_bytes.fetch_add(
                                                full_raw_bytes - encoded_bytes,
                                                std::sync::atomic::Ordering::Relaxed,
                                            );
                                        }
                                        shared
                                            .screen_motion_frames_sent
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        *shared.screen_sender_motion_canvas.write().unwrap() =
                                            Some(frame.clone());
                                        encoded_motion = Some(ScreenFrame::encode_motion_scroll(
                                            frame.rect,
                                            frame.format,
                                            frame.seq,
                                            mv.dx,
                                            mv.dy,
                                            exposed_rect,
                                            &compressed,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if encoded_motion.is_none() {
                if is_dirty {
                    shared
                        .screen_motion_fallback_frames_sent
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                *shared.screen_sender_motion_canvas.write().unwrap() = Some(frame.clone());
            }
            encoded_motion
        } else {
            if !frame.compressed() {
                *shared.screen_sender_motion_canvas.write().unwrap() = Some(frame.clone());
            }
            None
        };
        let is_motion = motion_frame_opt.is_some();

        // ADR-117 / v2.31 takes precedence over basic Tile-Grid when tile_cache_cfg.enabled
        let mut tile_resend_entry: Option<(u32, Vec<tetherly_core::DirtyTile>)> = None;
        let tile_cache_cfg = *shared.screen_tile_cache_config.read().unwrap();
        let tile_batch_cfg = *shared.screen_tile_batch_config.read().unwrap();
        let tile_motion_cfg = *shared.screen_tile_motion_config.read().unwrap();
        let tile_cfg = *shared.screen_tile_config.read().unwrap();
        let focus_cfg = *shared.screen_focus_config.read().unwrap();
        let palette_cfg = *shared.screen_tile_palette_config.read().unwrap();
        let predict_cfg = *shared.screen_tile_predict_config.read().unwrap();
        let cursor_pos = if focus_cfg.enabled {
            let stats = shared
                .screen_cursor_stats
                .lock()
                .ok()
                .map(|s| (s.current_x, s.current_y));
            if let Some((cx, cy)) = stats {
                if cx != 0 || cy != 0 {
                    Some((cx, cy))
                } else {
                    shared.cursor_last_pos.lock().ok().map(|p| *p)
                }
            } else {
                shared.cursor_last_pos.lock().ok().map(|p| *p)
            }
        } else {
            None
        };
        let focus_box = if focus_cfg.enabled {
            match focus_cfg.mode {
                tetherly_core::ScreenFocusMode::Box => Some((
                    focus_cfg.box_x,
                    focus_cfg.box_y,
                    focus_cfg.box_w,
                    focus_cfg.box_h,
                )),
                tetherly_core::ScreenFocusMode::Cursor => cursor_pos.map(|(cx, cy)| {
                    let r = focus_cfg.radius;
                    let x = cx.max(0) as u16;
                    let y = cy.max(0) as u16;
                    let bx = x.saturating_sub(r);
                    let by = y.saturating_sub(r);
                    let bw = r.saturating_mul(2);
                    let bh = r.saturating_mul(2);
                    (bx, by, bw, bh)
                }),
            }
        } else {
            None
        };

        let (tile_cache_frame_opt, tile_frame_opt, tile_batch_chunks_opt) = if tile_cache_cfg
            .enabled
            && !frame.compressed()
            && !is_motion
        {
            let prev_opt = shared.screen_sender_tile_canvas.read().unwrap().clone();
            let mut encoded_tile_cache = None;
            if let Some(prev) = &prev_opt {
                if prev.rect.w == frame.rect.w
                    && prev.rect.h == frame.rect.h
                    && prev.format == frame.format
                {
                    let tile_size = if tile_cfg.enabled {
                        tile_cfg.tile_size
                    } else {
                        tetherly_core::SCREEN_TILE_DEFAULT_SIZE
                    };
                    let (total_tiles, raw_dirty_tiles) =
                        tetherly_core::extract_dirty_tiles(prev, &frame, tile_size);
                    let (dirty_tiles, any_peripheral_skipped) = if focus_cfg.enabled {
                        let cadence = (focus_cfg.peripheral_skip_ratio as u64) + 1;
                        let send_peripheral = (frame.seq % cadence) == 0;
                        let mut kept = Vec::with_capacity(raw_dirty_tiles.len());
                        let mut skipped = false;
                        for tile in raw_dirty_tiles {
                            let in_focus = tetherly_core::is_tile_in_focus(
                                tile.x, tile.y, tile.w, tile.h, &focus_cfg, cursor_pos,
                            );
                            if in_focus {
                                shared
                                    .screen_focus_tiles_sent
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                kept.push(tile);
                            } else if send_peripheral {
                                shared
                                    .screen_focus_peripheral_sent
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                kept.push(tile);
                            } else {
                                shared
                                    .screen_focus_peripheral_skipped
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                shared.screen_focus_saved_bytes.fetch_add(
                                    tile.data.len() as u64,
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                                skipped = true;
                            }
                        }
                        (kept, skipped)
                    } else {
                        (raw_dirty_tiles, false)
                    };

                    let (dirty_tiles, any_saliency_skipped) = if saliency_cfg.enabled {
                        let (scheduled, crit, norm, bg, skipped) =
                            tetherly_core::ScreenTileSaliencyEvaluator::schedule_tiles(
                                dirty_tiles,
                                focus_box,
                                &saliency_cfg,
                                is_congested,
                            );
                        shared
                            .screen_tile_saliency_critical_tiles
                            .fetch_add(crit, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .screen_tile_saliency_normal_tiles
                            .fetch_add(norm, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .screen_tile_saliency_background_tiles
                            .fetch_add(bg, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .screen_tile_saliency_background_skipped
                            .fetch_add(skipped, std::sync::atomic::Ordering::Relaxed);
                        (scheduled, skipped > 0)
                    } else {
                        (dirty_tiles, false)
                    };
                    let any_skipped = any_peripheral_skipped || any_saliency_skipped;

                    if !dirty_tiles.is_empty() {
                        let mut cached_entries = Vec::with_capacity(dirty_tiles.len());
                        let mut dict = shared.screen_tile_cache_dict.lock().unwrap();
                        let mut any_lod_downsampled = false;
                        let mut lod_flags = Vec::with_capacity(dirty_tiles.len());
                        for tile in &dirty_tiles {
                            let hash = tetherly_core::fnv1a_hash64(&tile.data);
                            let (hit, cache_id) = dict.lookup_or_insert(hash);
                            if hit {
                                lod_flags.push(false);
                                shared
                                    .screen_tile_cache_hits
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let saved = (tile.data.len() as u64).saturating_sub(17);
                                shared
                                    .screen_tile_cache_saved_bytes
                                    .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                cached_entries.push(tetherly_core::CachedTileEntry {
                                    index: tile.index,
                                    x: tile.x,
                                    y: tile.y,
                                    w: tile.w,
                                    h: tile.h,
                                    cache_hit: true,
                                    cache_id,
                                    data: Vec::new(),
                                });
                            } else {
                                shared
                                    .screen_tile_cache_misses
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let raw_len = tile.data.len();
                                let motion_opt = if tile_motion_cfg.enabled {
                                    tetherly_core::compress_tile_motion(
                                        &tile.data,
                                        tile.x,
                                        tile.y,
                                        tile.w,
                                        tile.h,
                                        prev,
                                        &tile_motion_cfg,
                                    )
                                } else {
                                    None
                                };

                                let (to_send, subc) = if let Some((motion_subc, motion_payload)) =
                                    motion_opt
                                {
                                    shared
                                        .screen_tile_motion_tiles_sent
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    let saved = (raw_len as u64)
                                        .saturating_sub(motion_payload.len() as u64);
                                    shared
                                        .screen_tile_motion_bytes_saved
                                        .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                    lod_flags.push(false);
                                    (motion_payload, motion_subc)
                                } else {
                                    if tile_motion_cfg.enabled {
                                        shared
                                            .screen_tile_motion_fallback_tiles_sent
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    let (target_lod, is_lod) = if lod_cfg.enabled {
                                        let (_, tier) = if saliency_cfg.enabled {
                                            tetherly_core::ScreenTileSaliencyEvaluator::evaluate_tile(tile, focus_box, &saliency_cfg)
                                        } else {
                                            (100, tetherly_core::TileSaliencyTier::Normal)
                                        };
                                        if tier == tetherly_core::TileSaliencyTier::Critical {
                                            (tetherly_core::TileLodLevel::Lod0, false)
                                        } else if lod_cfg.auto_lod_on_congestion {
                                            if is_congested {
                                                if tier
                                                    == tetherly_core::TileSaliencyTier::Background
                                                    && lod_cfg.max_lod >= 2
                                                {
                                                    (tetherly_core::TileLodLevel::Lod2, true)
                                                } else if lod_cfg.max_lod >= 1 {
                                                    if !saliency_cfg.enabled && lod_cfg.max_lod >= 2
                                                    {
                                                        (tetherly_core::TileLodLevel::Lod2, true)
                                                    } else {
                                                        (tetherly_core::TileLodLevel::Lod1, true)
                                                    }
                                                } else {
                                                    (tetherly_core::TileLodLevel::Lod0, false)
                                                }
                                            } else {
                                                (tetherly_core::TileLodLevel::Lod0, false)
                                            }
                                        } else {
                                            if (tier == tetherly_core::TileSaliencyTier::Background
                                                || !saliency_cfg.enabled)
                                                && lod_cfg.max_lod >= 2
                                            {
                                                (tetherly_core::TileLodLevel::Lod2, true)
                                            } else if lod_cfg.max_lod >= 1 {
                                                (tetherly_core::TileLodLevel::Lod1, true)
                                            } else {
                                                (tetherly_core::TileLodLevel::Lod0, false)
                                            }
                                        }
                                    } else {
                                        (tetherly_core::TileLodLevel::Lod0, false)
                                    };
                                    if is_lod {
                                        any_lod_downsampled = true;
                                    }
                                    lod_flags.push(is_lod);

                                    if target_lod != tetherly_core::TileLodLevel::Lod0 {
                                        let (subc, comp) = tetherly_core::compress_tile_lod(
                                            &tile.data,
                                            tile.w,
                                            tile.h,
                                            target_lod,
                                            shared.screen_codec.as_ref(),
                                        );
                                        let saved =
                                            (raw_len as u64).saturating_sub(comp.len() as u64);
                                        shared
                                            .screen_tile_lod_bytes_saved
                                            .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                        match target_lod {
                                            tetherly_core::TileLodLevel::Lod1 => {
                                                shared.screen_tile_lod1_tiles.fetch_add(
                                                    1,
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                            }
                                            tetherly_core::TileLodLevel::Lod2 => {
                                                shared.screen_tile_lod2_tiles.fetch_add(
                                                    1,
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                            }
                                            _ => {}
                                        }
                                        (comp, subc)
                                    } else {
                                        if lod_cfg.enabled {
                                            shared
                                                .screen_tile_lod0_tiles
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        if palette_cfg.enabled {
                                            let (subcodec, encoded) =
                                                tetherly_core::compress_tile_palette(
                                                    &tile.data,
                                                    tile.w,
                                                    tile.h,
                                                    &palette_cfg,
                                                );
                                            if subcodec == tetherly_core::TILE_SUBCODEC_SOLID
                                                || subcodec == tetherly_core::TILE_SUBCODEC_BILEVEL
                                                || subcodec
                                                    == tetherly_core::TILE_SUBCODEC_PALETTE16
                                            {
                                                (encoded, subcodec)
                                            } else if predict_cfg.enabled {
                                                let (pred_subc, pred_data) =
                                                    tetherly_core::compress_tile_predictive(
                                                        &tile.data,
                                                        tile.w,
                                                        tile.h,
                                                        &predict_cfg,
                                                        shared.screen_codec.as_ref(),
                                                    );
                                                if pred_subc
                                                    == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD
                                                    && pred_data.len() < raw_len
                                                {
                                                    (
                                                        pred_data,
                                                        tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD,
                                                    )
                                                } else {
                                                    let comp = if let Ok(compressed) = shared
                                                        .screen_codec
                                                        .compress_frame(&tile.data, tile.w, tile.h)
                                                    {
                                                        if compressed.len() < raw_len {
                                                            compressed
                                                        } else {
                                                            tile.data.clone()
                                                        }
                                                    } else {
                                                        tile.data.clone()
                                                    };
                                                    (comp, tetherly_core::TILE_SUBCODEC_RAW)
                                                }
                                            } else {
                                                let comp = if let Ok(compressed) = shared
                                                    .screen_codec
                                                    .compress_frame(&tile.data, tile.w, tile.h)
                                                {
                                                    if compressed.len() < raw_len {
                                                        compressed
                                                    } else {
                                                        tile.data.clone()
                                                    }
                                                } else {
                                                    tile.data.clone()
                                                };
                                                (comp, tetherly_core::TILE_SUBCODEC_RAW)
                                            }
                                        } else if predict_cfg.enabled {
                                            let (pred_subc, pred_data) =
                                                tetherly_core::compress_tile_predictive(
                                                    &tile.data,
                                                    tile.w,
                                                    tile.h,
                                                    &predict_cfg,
                                                    shared.screen_codec.as_ref(),
                                                );
                                            if pred_subc
                                                == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD
                                                && pred_data.len() < raw_len
                                            {
                                                (
                                                    pred_data,
                                                    tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD,
                                                )
                                            } else {
                                                let comp = if let Ok(compressed) = shared
                                                    .screen_codec
                                                    .compress_frame(&tile.data, tile.w, tile.h)
                                                {
                                                    if compressed.len() < raw_len {
                                                        compressed
                                                    } else {
                                                        tile.data.clone()
                                                    }
                                                } else {
                                                    tile.data.clone()
                                                };
                                                (comp, tetherly_core::TILE_SUBCODEC_RAW)
                                            }
                                        } else {
                                            let comp = if let Ok(compressed) = shared
                                                .screen_codec
                                                .compress_frame(&tile.data, tile.w, tile.h)
                                            {
                                                if compressed.len() < raw_len {
                                                    compressed
                                                } else {
                                                    tile.data.clone()
                                                }
                                            } else {
                                                tile.data.clone()
                                            };
                                            (comp, tetherly_core::TILE_SUBCODEC_RAW)
                                        }
                                    }
                                };
                                if palette_cfg.enabled {
                                    let saved =
                                        (raw_len as u64).saturating_sub(to_send.len() as u64);
                                    match subc {
                                        tetherly_core::TILE_SUBCODEC_SOLID => {
                                            shared
                                                .screen_tile_palette_solid_count
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            shared.screen_tile_palette_saved_bytes.fetch_add(
                                                saved,
                                                std::sync::atomic::Ordering::Relaxed,
                                            );
                                        }
                                        tetherly_core::TILE_SUBCODEC_BILEVEL => {
                                            shared
                                                .screen_tile_palette_bilevel_count
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            shared.screen_tile_palette_saved_bytes.fetch_add(
                                                saved,
                                                std::sync::atomic::Ordering::Relaxed,
                                            );
                                        }
                                        tetherly_core::TILE_SUBCODEC_PALETTE16 => {
                                            shared
                                                .screen_tile_palette_palette_count
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            shared.screen_tile_palette_saved_bytes.fetch_add(
                                                saved,
                                                std::sync::atomic::Ordering::Relaxed,
                                            );
                                        }
                                        _ => {
                                            shared
                                                .screen_tile_palette_truecolor_count
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                    }
                                }
                                if predict_cfg.enabled
                                    && subc == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD
                                {
                                    let saved =
                                        (raw_len as u64).saturating_sub(to_send.len() as u64);
                                    shared
                                        .screen_tile_predict_tiles_count
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    shared
                                        .screen_tile_predict_saved_bytes
                                        .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                }
                                cached_entries.push(tetherly_core::CachedTileEntry {
                                    index: tile.index,
                                    x: tile.x,
                                    y: tile.y,
                                    w: tile.w,
                                    h: tile.h,
                                    cache_hit: false,
                                    cache_id,
                                    data: to_send,
                                });
                            }
                        }
                        drop(dict);
                        if any_skipped || any_lod_downsampled {
                            let mut prev_canvas = prev.clone();
                            for (t, was_lod) in dirty_tiles.iter().zip(lod_flags.iter()) {
                                if !*was_lod {
                                    let _ =
                                        prev_canvas.apply_cached_tile(t.x, t.y, t.w, t.h, &t.data);
                                }
                            }
                            *shared.screen_sender_tile_canvas.write().unwrap() = Some(prev_canvas);
                        } else {
                            *shared.screen_sender_tile_canvas.write().unwrap() =
                                Some(frame.clone());
                        }
                        encoded_tile_cache = Some(ScreenFrame::encode_tile_cache(
                            frame.seq,
                            frame.rect,
                            frame.format,
                            tile_size,
                            total_tiles,
                            &cached_entries,
                        ));
                    }
                }
            }
            if encoded_tile_cache.is_none()
                && (prev_opt.is_none()
                    || (!focus_cfg.enabled
                        && !saliency_cfg.enabled
                        && !lod_cfg.enabled
                        && !tile_motion_cfg.enabled))
            {
                *shared.screen_sender_tile_canvas.write().unwrap() = Some(frame.clone());
            }
            (encoded_tile_cache, None, None)
        } else if (tile_cfg.enabled
            || focus_cfg.enabled
            || palette_cfg.enabled
            || predict_cfg.enabled
            || saliency_cfg.enabled
            || lod_cfg.enabled
            || tile_batch_cfg.enabled
            || tile_motion_cfg.enabled)
            && !frame.compressed()
            && !is_motion
        {
            let prev_opt = shared.screen_sender_tile_canvas.read().unwrap().clone();
            let mut encoded_tile = None;
            let mut encoded_tile_batch = None;
            if let Some(prev) = &prev_opt {
                if prev.rect.w == frame.rect.w
                    && prev.rect.h == frame.rect.h
                    && prev.format == frame.format
                {
                    let tile_size = if tile_cfg.enabled {
                        tile_cfg.tile_size
                    } else {
                        tetherly_core::SCREEN_TILE_DEFAULT_SIZE
                    };
                    let (total_tiles, raw_dirty_tiles) =
                        tetherly_core::extract_dirty_tiles(prev, &frame, tile_size);
                    let (dirty_tiles, any_peripheral_skipped) = if focus_cfg.enabled {
                        let cadence = (focus_cfg.peripheral_skip_ratio as u64) + 1;
                        let send_peripheral = (frame.seq % cadence) == 0;
                        let mut kept = Vec::with_capacity(raw_dirty_tiles.len());
                        let mut skipped = false;
                        for tile in raw_dirty_tiles {
                            let in_focus = tetherly_core::is_tile_in_focus(
                                tile.x, tile.y, tile.w, tile.h, &focus_cfg, cursor_pos,
                            );
                            if in_focus {
                                shared
                                    .screen_focus_tiles_sent
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                kept.push(tile);
                            } else if send_peripheral {
                                shared
                                    .screen_focus_peripheral_sent
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                kept.push(tile);
                            } else {
                                shared
                                    .screen_focus_peripheral_skipped
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                shared.screen_focus_saved_bytes.fetch_add(
                                    tile.data.len() as u64,
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                                skipped = true;
                            }
                        }
                        (kept, skipped)
                    } else {
                        (raw_dirty_tiles, false)
                    };

                    let (dirty_tiles, any_saliency_skipped) = if saliency_cfg.enabled {
                        let (scheduled, crit, norm, bg, skipped) =
                            tetherly_core::ScreenTileSaliencyEvaluator::schedule_tiles(
                                dirty_tiles,
                                focus_box,
                                &saliency_cfg,
                                is_congested,
                            );
                        shared
                            .screen_tile_saliency_critical_tiles
                            .fetch_add(crit, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .screen_tile_saliency_normal_tiles
                            .fetch_add(norm, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .screen_tile_saliency_background_tiles
                            .fetch_add(bg, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .screen_tile_saliency_background_skipped
                            .fetch_add(skipped, std::sync::atomic::Ordering::Relaxed);
                        (scheduled, skipped > 0)
                    } else {
                        (dirty_tiles, false)
                    };
                    let any_skipped = any_peripheral_skipped || any_saliency_skipped;

                    let threshold_ok = focus_cfg.enabled
                        || palette_cfg.enabled
                        || predict_cfg.enabled
                        || saliency_cfg.enabled
                        || lod_cfg.enabled
                        || tile_batch_cfg.enabled
                        || tile_motion_cfg.enabled
                        || dirty_tiles.len() < ((total_tiles as usize) * 3 / 4).max(1);
                    if !dirty_tiles.is_empty() && threshold_ok {
                        let mut compressed_tiles = Vec::with_capacity(dirty_tiles.len());
                        let mut payload_bytes = 6u64;
                        let mut any_lod_downsampled = false;
                        let mut lod_flags = Vec::with_capacity(dirty_tiles.len());
                        for tile in &dirty_tiles {
                            let raw_len = tile.data.len();
                            let motion_opt = if tile_motion_cfg.enabled {
                                tetherly_core::compress_tile_motion(
                                    &tile.data,
                                    tile.x,
                                    tile.y,
                                    tile.w,
                                    tile.h,
                                    prev,
                                    &tile_motion_cfg,
                                )
                            } else {
                                None
                            };

                            let (to_send, subc) = if let Some((motion_subc, motion_payload)) =
                                motion_opt
                            {
                                shared
                                    .screen_tile_motion_tiles_sent
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let saved =
                                    (raw_len as u64).saturating_sub(motion_payload.len() as u64);
                                shared
                                    .screen_tile_motion_bytes_saved
                                    .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                lod_flags.push(false);
                                (motion_payload, motion_subc)
                            } else {
                                if tile_motion_cfg.enabled {
                                    shared
                                        .screen_tile_motion_fallback_tiles_sent
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                                let (target_lod, is_lod) = if lod_cfg.enabled {
                                    let (_, tier) = if saliency_cfg.enabled {
                                        tetherly_core::ScreenTileSaliencyEvaluator::evaluate_tile(
                                            tile,
                                            focus_box,
                                            &saliency_cfg,
                                        )
                                    } else {
                                        (100, tetherly_core::TileSaliencyTier::Normal)
                                    };
                                    if tier == tetherly_core::TileSaliencyTier::Critical {
                                        (tetherly_core::TileLodLevel::Lod0, false)
                                    } else if lod_cfg.auto_lod_on_congestion {
                                        if is_congested {
                                            if tier == tetherly_core::TileSaliencyTier::Background
                                                && lod_cfg.max_lod >= 2
                                            {
                                                (tetherly_core::TileLodLevel::Lod2, true)
                                            } else if lod_cfg.max_lod >= 1 {
                                                if !saliency_cfg.enabled && lod_cfg.max_lod >= 2 {
                                                    (tetherly_core::TileLodLevel::Lod2, true)
                                                } else {
                                                    (tetherly_core::TileLodLevel::Lod1, true)
                                                }
                                            } else {
                                                (tetherly_core::TileLodLevel::Lod0, false)
                                            }
                                        } else {
                                            (tetherly_core::TileLodLevel::Lod0, false)
                                        }
                                    } else {
                                        if (tier == tetherly_core::TileSaliencyTier::Background
                                            || !saliency_cfg.enabled)
                                            && lod_cfg.max_lod >= 2
                                        {
                                            (tetherly_core::TileLodLevel::Lod2, true)
                                        } else if lod_cfg.max_lod >= 1 {
                                            (tetherly_core::TileLodLevel::Lod1, true)
                                        } else {
                                            (tetherly_core::TileLodLevel::Lod0, false)
                                        }
                                    }
                                } else {
                                    (tetherly_core::TileLodLevel::Lod0, false)
                                };
                                if is_lod {
                                    any_lod_downsampled = true;
                                }
                                lod_flags.push(is_lod);

                                if target_lod != tetherly_core::TileLodLevel::Lod0 {
                                    let (subc, comp) = tetherly_core::compress_tile_lod(
                                        &tile.data,
                                        tile.w,
                                        tile.h,
                                        target_lod,
                                        shared.screen_codec.as_ref(),
                                    );
                                    let saved = (raw_len as u64).saturating_sub(comp.len() as u64);
                                    shared
                                        .screen_tile_lod_bytes_saved
                                        .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                    match target_lod {
                                        tetherly_core::TileLodLevel::Lod1 => {
                                            shared
                                                .screen_tile_lod1_tiles
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        tetherly_core::TileLodLevel::Lod2 => {
                                            shared
                                                .screen_tile_lod2_tiles
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        _ => {}
                                    }
                                    (comp, subc)
                                } else {
                                    if lod_cfg.enabled {
                                        shared
                                            .screen_tile_lod0_tiles
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    if palette_cfg.enabled {
                                        let (subcodec, encoded) =
                                            tetherly_core::compress_tile_palette(
                                                &tile.data,
                                                tile.w,
                                                tile.h,
                                                &palette_cfg,
                                            );
                                        if subcodec == tetherly_core::TILE_SUBCODEC_SOLID
                                            || subcodec == tetherly_core::TILE_SUBCODEC_BILEVEL
                                            || subcodec == tetherly_core::TILE_SUBCODEC_PALETTE16
                                        {
                                            (encoded, subcodec)
                                        } else if predict_cfg.enabled {
                                            let (pred_subc, pred_data) =
                                                tetherly_core::compress_tile_predictive(
                                                    &tile.data,
                                                    tile.w,
                                                    tile.h,
                                                    &predict_cfg,
                                                    shared.screen_codec.as_ref(),
                                                );
                                            if pred_subc
                                                == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD
                                                && pred_data.len() < raw_len
                                            {
                                                (
                                                    pred_data,
                                                    tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD,
                                                )
                                            } else {
                                                let comp = if let Ok(compressed) = shared
                                                    .screen_codec
                                                    .compress_frame(&tile.data, tile.w, tile.h)
                                                {
                                                    if compressed.len() < raw_len {
                                                        compressed
                                                    } else {
                                                        tile.data.clone()
                                                    }
                                                } else {
                                                    tile.data.clone()
                                                };
                                                (comp, tetherly_core::TILE_SUBCODEC_RAW)
                                            }
                                        } else {
                                            let comp = if let Ok(compressed) = shared
                                                .screen_codec
                                                .compress_frame(&tile.data, tile.w, tile.h)
                                            {
                                                if compressed.len() < raw_len {
                                                    compressed
                                                } else {
                                                    tile.data.clone()
                                                }
                                            } else {
                                                tile.data.clone()
                                            };
                                            (comp, tetherly_core::TILE_SUBCODEC_RAW)
                                        }
                                    } else if predict_cfg.enabled {
                                        let (pred_subc, pred_data) =
                                            tetherly_core::compress_tile_predictive(
                                                &tile.data,
                                                tile.w,
                                                tile.h,
                                                &predict_cfg,
                                                shared.screen_codec.as_ref(),
                                            );
                                        if pred_subc == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD
                                            && pred_data.len() < raw_len
                                        {
                                            (pred_data, tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD)
                                        } else {
                                            let comp = if let Ok(compressed) = shared
                                                .screen_codec
                                                .compress_frame(&tile.data, tile.w, tile.h)
                                            {
                                                if compressed.len() < raw_len {
                                                    compressed
                                                } else {
                                                    tile.data.clone()
                                                }
                                            } else {
                                                tile.data.clone()
                                            };
                                            (comp, tetherly_core::TILE_SUBCODEC_RAW)
                                        }
                                    } else {
                                        let comp = if let Ok(compressed) = shared
                                            .screen_codec
                                            .compress_frame(&tile.data, tile.w, tile.h)
                                        {
                                            if compressed.len() < raw_len {
                                                compressed
                                            } else {
                                                tile.data.clone()
                                            }
                                        } else {
                                            tile.data.clone()
                                        };
                                        (comp, tetherly_core::TILE_SUBCODEC_RAW)
                                    }
                                }
                            };

                            if palette_cfg.enabled {
                                let saved = (raw_len as u64).saturating_sub(to_send.len() as u64);
                                match subc {
                                    tetherly_core::TILE_SUBCODEC_SOLID => {
                                        shared
                                            .screen_tile_palette_solid_count
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        shared
                                            .screen_tile_palette_saved_bytes
                                            .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    tetherly_core::TILE_SUBCODEC_BILEVEL => {
                                        shared
                                            .screen_tile_palette_bilevel_count
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        shared
                                            .screen_tile_palette_saved_bytes
                                            .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    tetherly_core::TILE_SUBCODEC_PALETTE16 => {
                                        shared
                                            .screen_tile_palette_palette_count
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        shared
                                            .screen_tile_palette_saved_bytes
                                            .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    _ => {
                                        shared
                                            .screen_tile_palette_truecolor_count
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                }
                            }
                            if predict_cfg.enabled
                                && subc == tetherly_core::TILE_SUBCODEC_PREDICT_ZSTD
                            {
                                let saved = (raw_len as u64).saturating_sub(to_send.len() as u64);
                                shared
                                    .screen_tile_predict_tiles_count
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                shared
                                    .screen_tile_predict_saved_bytes
                                    .fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
                            }

                            payload_bytes += 14 + to_send.len() as u64;
                            compressed_tiles.push(tetherly_core::DirtyTile {
                                data: to_send,
                                ..tile.clone()
                            });
                        }
                        let full_raw_bytes = (frame.rect.w as u64)
                            * (frame.rect.h as u64)
                            * (frame.format.bpp() as u64);
                        if full_raw_bytes > payload_bytes {
                            shared.screen_tile_saved_bytes.fetch_add(
                                full_raw_bytes - payload_bytes,
                                std::sync::atomic::Ordering::Relaxed,
                            );
                        }
                        let count = compressed_tiles.len() as u64;
                        shared
                            .screen_tile_frames_sent
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .screen_tile_dirty_tiles_sent
                            .fetch_add(count, std::sync::atomic::Ordering::Relaxed);
                        let skipped = (total_tiles as u64).saturating_sub(count);
                        shared
                            .screen_tile_skipped_count
                            .fetch_add(skipped, std::sync::atomic::Ordering::Relaxed);

                        if any_skipped || any_lod_downsampled {
                            let mut prev_canvas = prev.clone();
                            for (t, was_lod) in dirty_tiles.iter().zip(lod_flags.iter()) {
                                if !*was_lod {
                                    let _ =
                                        prev_canvas.apply_cached_tile(t.x, t.y, t.w, t.h, &t.data);
                                }
                            }
                            *shared.screen_sender_tile_canvas.write().unwrap() = Some(prev_canvas);
                        } else {
                            *shared.screen_sender_tile_canvas.write().unwrap() =
                                Some(frame.clone());
                        }

                        tile_resend_entry = Some((frame.seq as u32, compressed_tiles.clone()));
                        shared
                            .screen_tile_resend_buffer
                            .write()
                            .unwrap()
                            .push_frame(frame.seq as u32, compressed_tiles.clone());
                        if tile_batch_cfg.enabled {
                            let batch_id = shared
                                .screen_tile_batches_sent
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                as u32
                                + 1;
                            let chunks = tetherly_core::chunk_dirty_tiles(
                                frame.seq,
                                frame.rect,
                                frame.format,
                                compressed_tiles.clone(),
                                tile_batch_cfg.target_chunk_bytes as usize,
                                tile_size,
                                total_tiles,
                                batch_id,
                            );
                            let chunk_count = chunks.len() as u64;
                            shared
                                .screen_tile_chunks_sent
                                .fetch_add(chunk_count, std::sync::atomic::Ordering::Relaxed);
                            let total_bytes: u64 =
                                chunks.iter().map(|c| c.bytes.len() as u64).sum();
                            shared
                                .screen_tile_batch_bytes_total
                                .fetch_add(total_bytes, std::sync::atomic::Ordering::Relaxed);
                            encoded_tile_batch = Some(chunks);
                        } else {
                            encoded_tile = Some(ScreenFrame::encode_tile_grid(
                                frame.seq,
                                frame.rect,
                                frame.format,
                                tile_size,
                                total_tiles,
                                &compressed_tiles,
                            ));
                        }
                    }
                }
            }
            if encoded_tile.is_none()
                && encoded_tile_batch.is_none()
                && (prev_opt.is_none()
                    || (!focus_cfg.enabled
                        && !saliency_cfg.enabled
                        && !lod_cfg.enabled
                        && !tile_batch_cfg.enabled))
            {
                *shared.screen_sender_tile_canvas.write().unwrap() = Some(frame.clone());
            }
            (None, encoded_tile, encoded_tile_batch)
        } else {
            if !frame.compressed() {
                *shared.screen_sender_tile_canvas.write().unwrap() = Some(frame.clone());
            }
            (None, None, None)
        };
        let is_tile = tile_frame_opt.is_some();
        let is_tile_cache = tile_cache_frame_opt.is_some();
        let is_tile_batch = tile_batch_chunks_opt.is_some();

        let frame = if let Some(cf) = tile_cache_frame_opt {
            cf
        } else if let Some(chunks) = &tile_batch_chunks_opt {
            chunks[0].clone()
        } else if let Some(mf) = motion_frame_opt {
            mf
        } else if let Some(tf) = tile_frame_opt {
            tf
        } else if is_ltr_recovery && !frame.compressed() {
            let golden_opt = shared.screen_sender_ltr_canvas.read().unwrap().clone();
            match golden_opt {
                Some(golden)
                    if golden.rect.w == frame.rect.w
                        && golden.rect.h == frame.rect.h
                        && golden.format == frame.format =>
                {
                    let mut tracker = shared.screen_damage_tracker.lock().expect("damage tracker");
                    let report = tracker.evaluate_rgba(
                        &golden.bytes,
                        &frame.bytes,
                        frame.rect.w as u32,
                        frame.rect.h as u32,
                    );
                    drop(tracker);
                    let rect = report
                        .bounding_rect
                        .unwrap_or(tetherly_core::ScreenDamageRect {
                            x: 0,
                            y: 0,
                            width: 1.min(frame.rect.w),
                            height: 1.min(frame.rect.h),
                        });
                    let patch = frame.extract_sub_rect(rect.x, rect.y, rect.width, rect.height)?;
                    let compressed = shared.screen_codec.compress_frame(
                        &patch.bytes,
                        patch.rect.w,
                        patch.rect.h,
                    )?;
                    let full_raw_bytes =
                        (frame.rect.w as u64) * (frame.rect.h as u64) * (frame.format.bpp() as u64);
                    let patch_bytes = compressed.len() as u64;
                    if full_raw_bytes > patch_bytes {
                        shared.screen_ltr_saved_burst_bytes.fetch_add(
                            full_raw_bytes - patch_bytes,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                    }
                    shared
                        .screen_ltr_recoveries_completed
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    ScreenFrame {
                        codec_tag: tetherly_core::SCREEN_COMPRESS_LTR,
                        bytes: compressed,
                        ..patch
                    }
                }
                _ => {
                    shared
                        .screen_delta_counter
                        .store(0, std::sync::atomic::Ordering::Relaxed);
                    shared
                        .screen_delta_keyframes_sent
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    frame
                }
            }
        } else if is_pir_active && !frame.compressed() {
            let cur_band = shared
                .screen_pir_current_band
                .load(std::sync::atomic::Ordering::Relaxed);
            let bands = pir_cfg.bands.clamp(
                tetherly_core::SCREEN_PIR_MIN_BANDS,
                tetherly_core::SCREEN_PIR_MAX_BANDS,
            );
            let (bx, by, bw, bh) = tetherly_core::compute_pir_band_rect(
                frame.rect.w as u32,
                frame.rect.h as u32,
                bands,
                cur_band,
            );
            let slice = frame.extract_sub_rect(bx as u16, by as u16, bw as u16, bh as u16)?;
            let compressed =
                shared
                    .screen_codec
                    .compress_frame(&slice.bytes, slice.rect.w, slice.rect.h)?;
            let next_band = (cur_band + 1) % bands;
            shared
                .screen_pir_current_band
                .store(next_band, std::sync::atomic::Ordering::Relaxed);
            shared
                .screen_pir_slices_sent
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if next_band == 0 {
                shared
                    .screen_pir_sweeps_completed
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if pir_cfg.mode == tetherly_core::ScreenPirMode::OnDemand {
                    shared
                        .screen_pir_active_sweep
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                }
            }
            ScreenFrame {
                codec_tag: tetherly_core::SCREEN_COMPRESS_DELTA,
                bytes: compressed,
                ..slice
            }
        } else if svc_cfg.is_enabled() && !frame.compressed() {
            // ADR-114 / v2.28: 2-Layer Temporal Scalability (SVC-T) Hierarchical Delta & Leaf Branch
            let is_t1 = (frame.seq % 2) != 0;
            if is_t1 {
                // Enhancement Layer (T1): strictly references latest T0 anchor; never updates T0 anchor
                let t0_opt = shared.screen_sender_t0_canvas.read().unwrap().clone();
                match t0_opt {
                    Some(t0_ref)
                        if t0_ref.rect.w == frame.rect.w
                            && t0_ref.rect.h == frame.rect.h
                            && t0_ref.format == frame.format =>
                    {
                        let mut tracker =
                            shared.screen_damage_tracker.lock().expect("damage tracker");
                        let report = tracker.evaluate_rgba(
                            &t0_ref.bytes,
                            &frame.bytes,
                            frame.rect.w as u32,
                            frame.rect.h as u32,
                        );
                        drop(tracker);
                        let rect =
                            report
                                .bounding_rect
                                .unwrap_or(tetherly_core::ScreenDamageRect {
                                    x: 0,
                                    y: 0,
                                    width: 1.min(frame.rect.w),
                                    height: 1.min(frame.rect.h),
                                });
                        let patch =
                            frame.extract_sub_rect(rect.x, rect.y, rect.width, rect.height)?;
                        let compressed = shared.screen_codec.compress_frame(
                            &patch.bytes,
                            patch.rect.w,
                            patch.rect.h,
                        )?;
                        let full_raw_bytes = (frame.rect.w as u64)
                            * (frame.rect.h as u64)
                            * (frame.format.bpp() as u64);
                        let patch_bytes = compressed.len() as u64;
                        if full_raw_bytes > patch_bytes {
                            shared.screen_svc_saved_bytes.fetch_add(
                                full_raw_bytes - patch_bytes,
                                std::sync::atomic::Ordering::Relaxed,
                            );
                        }
                        shared
                            .screen_svc_t1_frames_sent
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        ScreenFrame {
                            codec_tag: tetherly_core::SCREEN_COMPRESS_SVC_T1,
                            bytes: compressed,
                            ..patch
                        }
                    }
                    _ => {
                        shared
                            .screen_svc_t1_frames_sent
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        frame
                    }
                }
            } else {
                // Base Layer (T0): strictly references previous T0 anchor and updates T0 canvas
                shared
                    .screen_svc_t0_frames_sent
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let prev_t0_opt = shared.screen_sender_t0_canvas.read().unwrap().clone();
                match prev_t0_opt {
                    Some(prev_t0)
                        if prev_t0.rect.w == frame.rect.w
                            && prev_t0.rect.h == frame.rect.h
                            && prev_t0.format == frame.format =>
                    {
                        let mut tracker =
                            shared.screen_damage_tracker.lock().expect("damage tracker");
                        let report = tracker.evaluate_rgba(
                            &prev_t0.bytes,
                            &frame.bytes,
                            frame.rect.w as u32,
                            frame.rect.h as u32,
                        );
                        drop(tracker);
                        if let Some(rect) = report
                            .bounding_rect
                            .filter(|_| !report.is_static && report.dirty_ratio < 0.70)
                        {
                            let patch =
                                frame.extract_sub_rect(rect.x, rect.y, rect.width, rect.height)?;
                            let compressed = shared.screen_codec.compress_frame(
                                &patch.bytes,
                                patch.rect.w,
                                patch.rect.h,
                            )?;
                            let full_raw_bytes = (frame.rect.w as u64)
                                * (frame.rect.h as u64)
                                * (frame.format.bpp() as u64);
                            let patch_bytes = compressed.len() as u64;
                            if full_raw_bytes > patch_bytes {
                                shared.screen_delta_saved_bytes.fetch_add(
                                    full_raw_bytes - patch_bytes,
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                            }
                            *shared.screen_sender_t0_canvas.write().unwrap() = Some(frame.clone());
                            ScreenFrame {
                                codec_tag: tetherly_core::SCREEN_COMPRESS_DELTA,
                                bytes: compressed,
                                ..patch
                            }
                        } else {
                            *shared.screen_sender_t0_canvas.write().unwrap() = Some(frame.clone());
                            frame
                        }
                    }
                    _ => {
                        *shared.screen_sender_t0_canvas.write().unwrap() = Some(frame.clone());
                        frame
                    }
                }
            }
        } else {
            // ADR-109 / v2.23: Dynamic Differential Delta Patch & Temporal Compression
            let delta_cfg = *shared.screen_delta_config.read().unwrap();
            if delta_cfg.enabled && !frame.compressed() {
                let cur_counter = shared
                    .screen_delta_counter
                    .load(std::sync::atomic::Ordering::Relaxed);
                if let Some(rect) = bounding_rect.filter(|_| {
                    cur_counter < delta_cfg.keyframe_interval as u64
                        && is_dirty
                        && dirty_ratio < 0.70
                }) {
                    let patch = frame.extract_sub_rect(rect.x, rect.y, rect.width, rect.height)?;
                    let compressed = shared.screen_codec.compress_frame(
                        &patch.bytes,
                        patch.rect.w,
                        patch.rect.h,
                    )?;
                    let full_raw_bytes =
                        (frame.rect.w as u64) * (frame.rect.h as u64) * (frame.format.bpp() as u64);
                    let patch_bytes = compressed.len() as u64;
                    if full_raw_bytes > patch_bytes {
                        shared.screen_delta_saved_bytes.fetch_add(
                            full_raw_bytes - patch_bytes,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                    }
                    shared
                        .screen_delta_counter
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    shared
                        .screen_delta_frames_sent
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    ScreenFrame {
                        codec_tag: tetherly_core::SCREEN_COMPRESS_DELTA,
                        bytes: compressed,
                        ..patch
                    }
                } else {
                    shared
                        .screen_delta_counter
                        .store(0, std::sync::atomic::Ordering::Relaxed);
                    shared
                        .screen_delta_keyframes_sent
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    frame
                }
            } else {
                frame
            }
        };

        if is_tile || is_tile_cache || is_tile_batch || is_motion {
            if let Some(sel) = &shared.screen_encode_codec {
                sel.force_idr();
            }
        }
        let effective_dirty = is_dirty
            || is_pir_active
            || is_ltr_recovery
            || svc_cfg.is_enabled()
            || is_motion
            || is_tile
            || is_tile_cache
            || is_tile_batch;
        // ADR-089: run adaptive squelch decision *before* full-frame compression
        // so static frames suppressed by squelch skip CPU encoding and never
        // advance or reset the H.264 encoder reference via `force_idr()`.
        {
            let mut engine = shared.screen_engine.lock().expect("screen");
            if engine.state() != ScreenState::Streaming {
                engine.consume_pacing(frame_grab_us);
                return Ok(None);
            }
            let decision = engine.evaluate_squelch(effective_dirty, dirty_ratio, now_us);
            if decision == tetherly_core::ScreenSquelchDecision::SquelchSkip {
                engine.consume_pacing(frame_grab_us);
                return Ok(None);
            }
        }
        const SCREEN_FRAME_HEADER_LEN: usize = 31;
        let fits_wire_budget = |f: &ScreenFrame| {
            SCREEN_FRAME_HEADER_LEN.saturating_add(f.bytes.len())
                <= tetherly_core::screen::SCREEN_PAYLOAD_MAX
        };
        let mut frame = frame;
        let full_frame_codec = shared.screen_full_frame_codec.read().unwrap().clone();
        if !frame.compressed() {
            let mut compressed_candidate: Option<ScreenFrame> = None;
            if let Some(ref codec) = full_frame_codec {
                let encoded = codec.compress_frame(&frame.bytes, frame.rect.w, frame.rect.h)?;
                if encoded.is_empty() {
                    let mut engine = shared.screen_engine.lock().expect("screen");
                    engine.consume_pacing(frame_grab_us);
                    return Ok(None);
                }
                if encoded.len() < frame.bytes.len() {
                    compressed_candidate = Some(ScreenFrame {
                        seq: frame.seq,
                        rect: frame.rect,
                        format: frame.format,
                        codec_tag: codec.wire_tag(),
                        stride: frame.stride,
                        bytes: encoded,
                    });
                }
            }
            if let Some(cand) = compressed_candidate.take().filter(fits_wire_budget) {
                frame = cand;
            } else {
                // Frame still exceeds SCREEN_PAYLOAD_MAX (or full-frame codec was unset/unshrunk).
                // Try lossless Zstd fallback and progressive downscale + compress so Manual
                // presets (e.g. lossless/sharp on 4K/5K) recover instead of dropping endlessly.
                let fallback_codec = full_frame_codec
                    .as_deref()
                    .unwrap_or(shared.screen_codec.as_ref());
                let mut recovered: Option<ScreenFrame> = None;
                if !fits_wire_budget(&frame) {
                    if let Ok(z) =
                        shared
                            .screen_codec
                            .compress_frame(&frame.bytes, frame.rect.w, frame.rect.h)
                    {
                        if !z.is_empty() && z.len() < frame.bytes.len() {
                            let cand = ScreenFrame {
                                seq: frame.seq,
                                rect: frame.rect,
                                format: frame.format,
                                codec_tag: shared.screen_codec.wire_tag(),
                                stride: frame.stride,
                                bytes: z,
                            };
                            if fits_wire_budget(&cand) {
                                recovered = Some(cand);
                            }
                        }
                    }
                }
                if recovered.is_none() && !fits_wire_budget(&frame) {
                    for pct in [75u32, 50, 25] {
                        let Ok(scaled) = tetherly_core::screen::downscale_frame(&frame, pct) else {
                            continue;
                        };
                        if let Ok(enc) = fallback_codec.compress_frame(
                            &scaled.bytes,
                            scaled.rect.w,
                            scaled.rect.h,
                        ) {
                            if !enc.is_empty() && enc.len() < scaled.bytes.len() {
                                let cand = ScreenFrame {
                                    seq: scaled.seq,
                                    rect: scaled.rect,
                                    format: scaled.format,
                                    codec_tag: fallback_codec.wire_tag(),
                                    stride: scaled.stride,
                                    bytes: enc,
                                };
                                if fits_wire_budget(&cand) {
                                    recovered = Some(cand);
                                    break;
                                }
                            }
                        }
                        if fits_wire_budget(&scaled) {
                            recovered = Some(scaled);
                            break;
                        }
                    }
                }
                if let Some(rec) = recovered {
                    frame = rec;
                } else if let Some(cand) = compressed_candidate {
                    frame = cand;
                }
            }
        }
        // Guard against any single frame exceeding the compressed wire budget
        // (`SCREEN_PAYLOAD_MAX`) before queuing or advancing `in_flight`.
        if !fits_wire_budget(&frame) {
            *shared.screen_prev_frame.lock().expect("prev frame") = None;
            let (new_rate, new_fps, new_scale) = {
                let mut engine = shared.screen_engine.lock().expect("screen");
                engine.record_drop_with_time(now_us);
                engine.consume_pacing(frame_grab_us);
                (
                    engine.bitrate_bps(),
                    engine.fps_target(),
                    engine.scale_pct(),
                )
            };
            shared.screen_source.force_idr();
            if let Some(sel) = &shared.screen_encode_codec {
                sel.force_idr();
                sel.set_bitrate_bps(new_rate);
                sel.set_fps(new_fps);
                sel.set_scale_pct(new_scale);
            }
            shared.screen_source.set_bitrate_bps(new_rate);
            shared.screen_source.set_fps(new_fps);
            shared.screen_source.set_scale_pct(new_scale);
            warn!(
                payload_bytes = SCREEN_FRAME_HEADER_LEN + frame.bytes.len(),
                budget = tetherly_core::screen::SCREEN_PAYLOAD_MAX,
                w = frame.rect.w,
                h = frame.rect.h,
                new_scale,
                "screen frame exceeds SCREEN_PAYLOAD_MAX wire budget; dropping and adapting scale/bitrate"
            );
            return Ok(None);
        }

        let log_codec_tag = frame.codec_tag;
        let log_w = frame.rect.w;
        let log_h = frame.rect.h;
        let log_wire_bytes = frame.bytes.len();
        let (pushed, sent_count, mut outbound) = {
            let mut engine = shared.screen_engine.lock().expect("screen");
            let pushed = engine.push_with_time(frame, now_us);
            if pushed.is_none() {
                engine.consume_pacing(frame_grab_us);
                (None, 0, Vec::new())
            } else {
                let sent_count = engine.stats().sent;
                engine.consume_pacing(frame_grab_us);
                let outbound = engine.drain();
                (pushed, sent_count, outbound)
            }
        };
        if pushed.is_none() {
            return Ok(None);
        }
        if let Some(bytes) = pending_prev_bytes {
            *shared.screen_prev_frame.lock().expect("prev frame") = Some(bytes);
        }
        if let Some(pseq) = pushed {
            if sent_count == 1 {
                tracing::info!(
                    seq = pseq,
                    codec_tag = log_codec_tag,
                    w = log_w,
                    h = log_h,
                    wire_bytes = log_wire_bytes,
                    "first screen frame encoded for wire"
                );
            }
            if let Some((orig_seq, tiles)) = &tile_resend_entry {
                let mut buf = shared.screen_tile_resend_buffer.write().unwrap();
                buf.push_frame(pseq as u32, tiles.clone());
                if (pseq as u32) != *orig_seq {
                    buf.push_frame(*orig_seq, tiles.clone());
                }
            }
        }
        if let Some(chunks) = tile_batch_chunks_opt {
            if let Some(pseq) = pushed {
                if let Some(first) = outbound.first_mut() {
                    first.seq = pseq;
                }
                for mut chunk in chunks.into_iter().skip(1) {
                    chunk.seq = pseq;
                    outbound.push(chunk);
                }
            }
        }
        Ok(Some(outbound))
    }

    pub(super) async fn send_screen_frames(
        &self,
        frames: Vec<ScreenFrame>,
    ) -> Result<(), CoreError> {
        let Some(tx) = self.shared.screen_out.lock().await.clone() else {
            let mut engine = self.shared.screen_engine.lock().expect("screen");
            for f in &frames {
                engine.rollback_in_flight(f.seq);
            }
            return Err(CoreError::Json("screen channel closed".into()));
        };
        let pacing_us = self
            .shared
            .screen_tile_batch_config
            .read()
            .unwrap()
            .pacing_interval_us;
        let remaining_seqs: Vec<u64> = frames.iter().map(|f| f.seq).collect();
        for (f_idx, f) in frames.into_iter().enumerate() {
            let frame_seq = f.seq;
            if f_idx > 0
                && f.codec_tag == tetherly_core::SCREEN_COMPRESS_TILE_BATCH
                && pacing_us > 0
            {
                tokio::time::sleep(std::time::Duration::from_micros(pacing_us as u64)).await;
                self.shared
                    .screen_tile_batch_pacing_pauses
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let fec_res = {
                // §218-d: FEC shard encode (Reed-Solomon matrix math) must run
                // on the blocking pool, not the scheduler workers — the pump
                // task that awaits this is the very worker whose starvation
                // under encode load delayed the input chain (§218). All state
                // touched here is std-sync (screen_engine, clock), so the
                // closure is Send and blocking-pool safe.
                let shared = Arc::clone(&self.shared);
                tokio::task::spawn_blocking(move || {
                    // Executing means we are on the blocking pool by tokio's
                    // spawn_blocking contract (worker/blocking threads share
                    // a name, so the pool identity comes from this closure,
                    // not from thread_name).
                    Self::record_encode_thread("fec", &shared.screen_encode_thread);
                    let now_us = shared.clock.unix_us();
                    let mut engine = shared.screen_engine.lock().expect("screen");
                    let loss_ratio = match engine.network_health() {
                        tetherly_core::NetworkHealth::Healthy => 0.0,
                        tetherly_core::NetworkHealth::Warning => 0.015,
                        tetherly_core::NetworkHealth::Congested => 0.05,
                        tetherly_core::NetworkHealth::Critical => 0.10,
                    };
                    let frags =
                        engine.encode_frame_to_inner_frames_with_time(&f, loss_ratio, now_us)?;
                    let delays = engine.compute_packet_delays(frags.len());
                    Ok::<_, CoreError>((frags, delays))
                })
                .await
                .map_err(|join| CoreError::ScreenRefused(format!("fec encode task: {join}")))
            };
            let (frags, delays_us) = match fec_res {
                Ok(Ok(pair)) => pair,
                Ok(Err(CoreError::ScreenTooLarge)) => {
                    let now_us = self.shared.clock.unix_us();
                    let (new_rate, new_fps, new_scale) = {
                        let mut engine = self.shared.screen_engine.lock().expect("screen");
                        engine.rollback_in_flight(frame_seq);
                        engine.record_drop_with_time(now_us);
                        (
                            engine.bitrate_bps(),
                            engine.fps_target(),
                            engine.scale_pct(),
                        )
                    };
                    self.shared.screen_source.force_idr();
                    if let Some(sel) = &self.shared.screen_encode_codec {
                        sel.force_idr();
                        sel.set_bitrate_bps(new_rate);
                        sel.set_fps(new_fps);
                        sel.set_scale_pct(new_scale);
                    }
                    self.shared.screen_source.set_bitrate_bps(new_rate);
                    self.shared.screen_source.set_fps(new_fps);
                    self.shared.screen_source.set_scale_pct(new_scale);
                    warn!(
                        seq = frame_seq,
                        new_scale,
                        bitrate_bps = new_rate,
                        "screen frame exceeded wire budget during packetization; dropped and rolled back in_flight"
                    );
                    continue;
                }
                Ok(Err(e)) | Err(e) => {
                    let mut engine = self.shared.screen_engine.lock().expect("screen");
                    for &s in &remaining_seqs[f_idx..] {
                        engine.rollback_in_flight(s);
                    }
                    return Err(e);
                }
            };
            // Live video: under backpressure drop the whole frame rather than
            // stall the pump or grow memory without bound. A partial frame is
            // never queued, so the peer's assembler is never left mid-frame.
            if tx.capacity() < frags.len() {
                let can_fit_when_empty = frags.len() <= tx.max_capacity();
                let now_us = self.shared.clock.unix_us();
                let (new_rate, new_fps, new_scale) = {
                    let mut engine = self.shared.screen_engine.lock().expect("screen");
                    engine.rollback_in_flight(frame_seq);
                    engine.record_drop_with_time(now_us);
                    (
                        engine.bitrate_bps(),
                        engine.fps_target(),
                        engine.scale_pct(),
                    )
                };
                if can_fit_when_empty {
                    self.shared.screen_source.force_idr();
                }
                if let Some(sel) = &self.shared.screen_encode_codec {
                    if can_fit_when_empty {
                        sel.force_idr();
                    }
                    sel.set_bitrate_bps(new_rate);
                    sel.set_fps(new_fps);
                    sel.set_scale_pct(new_scale);
                }
                self.shared.screen_source.set_bitrate_bps(new_rate);
                self.shared.screen_source.set_fps(new_fps);
                self.shared.screen_source.set_scale_pct(new_scale);
                warn!(
                    need = frags.len(),
                    have = tx.capacity(),
                    max = tx.max_capacity(),
                    bitrate_bps = new_rate,
                    fps_target = new_fps,
                    scale_pct = new_scale,
                    "screen queue full; dropping frame and adapted 4D matrix"
                );
                continue;
            }
            let mut prev_delay = 0u64;
            for (idx, frag) in frags.into_iter().enumerate() {
                if let Some(&delay_us) = delays_us.get(idx) {
                    let step = delay_us.saturating_sub(prev_delay);
                    if step > 0 {
                        tokio::time::sleep(std::time::Duration::from_micros(step)).await;
                    }
                    prev_delay = delay_us;
                }
                match tx.try_send(frag) {
                    Ok(()) => {}
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        let now_us = self.shared.clock.unix_us();
                        let (new_rate, new_fps, new_scale) = {
                            let mut engine = self.shared.screen_engine.lock().expect("screen");
                            engine.rollback_in_flight(frame_seq);
                            engine.record_drop_with_time(now_us);
                            (
                                engine.bitrate_bps(),
                                engine.fps_target(),
                                engine.scale_pct(),
                            )
                        };
                        self.shared.screen_source.force_idr();
                        if let Some(sel) = &self.shared.screen_encode_codec {
                            sel.force_idr();
                            sel.set_bitrate_bps(new_rate);
                            sel.set_fps(new_fps);
                            sel.set_scale_pct(new_scale);
                        }
                        self.shared.screen_source.set_bitrate_bps(new_rate);
                        self.shared.screen_source.set_fps(new_fps);
                        self.shared.screen_source.set_scale_pct(new_scale);
                        warn!("screen queue saturated mid-frame; dropping tail fragments");
                        break;
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        let mut engine = self.shared.screen_engine.lock().expect("screen");
                        for &s in &remaining_seqs[f_idx..] {
                            engine.rollback_in_flight(s);
                        }
                        return Err(CoreError::Json("screen peer gone".into()));
                    }
                }
            }
        }
        let probe_frames: Vec<InnerFrame> = {
            let mut engine = self.shared.screen_engine.lock().expect("screen");
            let mut pf = Vec::new();
            while let Some(probe) = engine.pop_probe_packet() {
                if let Ok(f) = probe.to_inner() {
                    pf.push(f);
                }
            }
            pf
        };
        for pf in probe_frames {
            match tx.try_send(pf) {
                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    return Err(CoreError::Json("screen peer gone".into()));
                }
            }
        }
        let sync_frames: Vec<InnerFrame> = {
            let now_us = self.shared.clock.unix_us();
            let mut engine = self.shared.screen_engine.lock().expect("screen");
            engine.record_video_pts(now_us);
            engine.maybe_generate_sync_beacon(now_us);
            let mut sf = Vec::new();
            while let Some(sync_beacon) = engine.pop_sync_beacon() {
                if let Ok(f) = sync_beacon.to_inner() {
                    sf.push(f);
                }
            }
            sf
        };
        for sf in sync_frames {
            match tx.try_send(sf) {
                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    return Err(CoreError::Json("screen peer gone".into()));
                }
            }
        }
        Ok(())
    }

    pub async fn send_screen_control(&self, msg: ControlMsg) -> Result<(), CoreError> {
        if let Some(tx) = self.shared.screen_ctl.lock().await.clone() {
            return match tx.try_send(msg) {
                Ok(()) => Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    Err(CoreError::Json("screen control queue full".into()))
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    Err(CoreError::Json("screen peer gone".into()))
                }
            };
        }
        if let Some(tx) = self.shared.screen_out.lock().await.clone() {
            let frame = msg
                .to_frame()
                .map_err(|e| CoreError::Json(format!("bad control frame: {e}")))?;
            return match tx.try_send(frame) {
                Ok(()) => Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    Err(CoreError::Json("screen frame queue full".into()))
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    Err(CoreError::Json("screen peer gone".into()))
                }
            };
        }
        Err(CoreError::Json("screen control channel closed".into()))
    }

    pub(super) async fn send_screen_frame_raw(&self, frame: InnerFrame) -> Result<(), CoreError> {
        if let Some(tx) = self.shared.screen_out.lock().await.clone() {
            return match tx.try_send(frame) {
                Ok(()) => Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    Err(CoreError::Json("screen frame queue full".into()))
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    Err(CoreError::Json("screen peer gone".into()))
                }
            };
        }
        if let Some(tx) = self.shared.screen_client_out.lock().await.clone() {
            return match tx.try_send(frame) {
                Ok(()) => Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    Err(CoreError::Json("screen frame queue full".into()))
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    Err(CoreError::Json("screen peer gone".into()))
                }
            };
        }
        Err(CoreError::Json("screen channel closed".into()))
    }

    /// Notification signal fired whenever the outbound screen state enters Streaming.
    pub fn screen_pump_notify(&self) -> Arc<tokio::sync::Notify> {
        self.shared.screen_pump_wake.clone()
    }

    /// True while a screen stream is actively emitting frames.
    pub fn screen_is_streaming(&self) -> bool {
        let streaming = self
            .shared
            .screen_engine
            .lock()
            .expect("screen")
            .state()
            .is_streaming();
        self.shared
            .screen_streaming_active
            .store(streaming, Ordering::Relaxed);
        streaming
    }

    /// Check if target frame pacing interval has elapsed for the outbound screen pump (ADR-083).
    pub fn screen_is_pacing_ready(&self) -> bool {
        let now_us = self.shared.clock.unix_us();
        self.shared
            .screen_engine
            .lock()
            .expect("screen")
            .is_pacing_ready(now_us)
    }

    /// Dynamic sleep duration before the next outbound screen capture tick (ADR-083).
    /// Clamped to `1ms..=50ms` while streaming, or `50ms` when idle.
    pub fn screen_pacing_sleep_duration(&self) -> std::time::Duration {
        let now_us = self.shared.clock.unix_us();
        let engine = self.shared.screen_engine.lock().expect("screen");
        let streaming = engine.state().is_streaming();
        self.shared
            .screen_streaming_active
            .store(streaming, Ordering::Relaxed);
        if !streaming {
            return std::time::Duration::from_millis(50);
        }
        let rem_us = engine.remaining_pacing_us(now_us);
        std::time::Duration::from_micros(rem_us.clamp(1_000, 50_000))
    }

    #[cfg(test)]
    pub fn set_screen_last_frame_for_test(&self, frame: ScreenFrame) {
        self.publish_screen_last_frame(frame);
    }

    #[cfg(test)]
    pub fn set_screen_peer_watermark_enforced_for_test(&self, enforced: bool) {
        self.shared
            .screen_peer_watermark_enforced
            .store(enforced, Ordering::Relaxed);
    }

    #[doc(hidden)]
    pub fn set_screen_full_frame_codec_for_test(&self, codec: Option<Arc<dyn ScreenCodec>>) {
        *self.shared.screen_full_frame_codec.write().unwrap() = codec;
    }

    pub fn screen_state(&self) -> ScreenState {
        let state = self.shared.screen_engine.lock().expect("screen").state();
        self.shared
            .screen_streaming_active
            .store(state.is_streaming(), Ordering::Relaxed);
        state
    }

    pub fn screen_stats(&self) -> ScreenStats {
        self.shared.screen_engine.lock().expect("screen").stats()
    }

    /// Visitor-side receiver counters. All zeros until this node views a peer.
    /// Seq-decision trace of the active client-loop receiver: `(seq,
    /// accepted)` pairs, oldest first (diagnostics: cliff vs duplicates).
    pub fn screen_seq_trace(&self) -> Vec<(u64, bool)> {
        self.shared
            .screen_seq_trace
            .lock()
            .expect("seq trace")
            .clone()
    }

    pub fn screen_rx_stats(&self) -> ScreenStats {
        *self.shared.screen_rx_stats.lock().expect("screen rx")
    }

    /// 95th-percentile host-side frame interval in microseconds, or `None`
    /// before two frames have shipped. Wall-clock: this is the M5.1 budget
    /// measurement on real hardware.
    pub fn screen_latency_p95_us(&self) -> Option<u64> {
        self.shared
            .screen_interval
            .lock()
            .expect("interval")
            .p95_us()
    }

    pub fn screen_sink_snapshot(&self) -> MemoryScreenSink {
        self.shared.screen_observer.lock().expect("sink").clone()
    }

    /// §218-d: thread name that last executed the pump's blocking-encode
    /// stage, plus the thread name of any heavy encode-path execution that
    /// bypassed the blocking pool (empty means none — the invariant).
    pub fn screen_encode_thread_report(&self) -> (String, String) {
        (
            self.shared
                .screen_encode_thread
                .lock()
                .expect("encode thread")
                .clone(),
            self.shared
                .screen_inline_encode_thread
                .lock()
                .expect("inline encode thread")
                .clone(),
        )
    }

    /// §218-d: record the executing thread into `slot`, tagged with the
    /// probe site. Heavy encode-path stages record only from inside their
    /// `spawn_blocking` closures (blocking slot); a record landing in the
    /// inline slot means a heavy stage executed outside the closures — the
    /// regression the test suite asserts against.
    fn record_encode_thread(site: &str, slot: &std::sync::Mutex<String>) {
        let name = std::thread::current().name().unwrap_or("").to_string();
        if let Ok(mut guard) = slot.lock() {
            *guard = format!("{site}:{name}");
        }
    }

    /// Resolve a remote desktop preset name (plus optional manual overrides)
    /// into a `ControlMsg::SetStreamEncoder`, send it over the open screen
    /// channel (`45720`), update local receiver playout mode, and store the
    /// active preset name.
    pub async fn screen_apply_remote_preset(
        &self,
        req: &tetherly_api::RemoteSessionPresetRequest,
    ) -> Result<String, CoreError> {
        let preset_name = req
            .preset
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "smooth".to_string());

        let (mut codec, mut scale_pct, mut fps, mut profile, mut bitrate_kbps, mut qp_max) =
            match preset_name.as_str() {
                "auto" => (2u8, 100u8, 60u8, 2u8, 6000u16, 30u8),
                "ultra_smooth" => (2u8, 50u8, 20u8, 2u8, 600u16, 44u8),
                "smooth" => (2, 75, 30, 2, 1500, 40),
                "balanced" => (2, 100, 30, 1, 2500, 34),
                "sharp" => (2, 100, 30, 1, 4500, 26),
                "lossless" => (1, 100, 24, 1, 0, 0),
                other => {
                    return Err(CoreError::InvalidPayload(format!(
                        "unknown remote preset '{other}' (expected auto|ultra_smooth|smooth|balanced|sharp|lossless)"
                    )));
                }
            };

        if let Some(c) = req.codec.as_deref().map(str::trim) {
            codec = match c.to_ascii_lowercase().as_str() {
                "zstd" => 1,
                "h264" => 2,
                other => {
                    return Err(CoreError::InvalidPayload(format!(
                        "unknown codec '{other}' (expected h264|zstd)"
                    )));
                }
            };
        }
        if let Some(s) = req.scale_pct {
            scale_pct = s.clamp(25, 100) as u8;
        }
        if let Some(f) = req.fps {
            fps = f.clamp(5, 60) as u8;
        }
        if let Some(b) = req.bitrate_kbps {
            bitrate_kbps = b.clamp(200, 20_000) as u16;
        }
        if let Some(p) = req.profile.as_deref().map(str::trim) {
            profile = match p.to_ascii_lowercase().as_str() {
                "text" => 1,
                "motion" => 2,
                other => {
                    return Err(CoreError::InvalidPayload(format!(
                        "unknown profile '{other}' (expected text|motion)"
                    )));
                }
            };
        }
        if let Some(q) = req.qp_max {
            qp_max = q.clamp(10, 51);
        }

        self.screen_set_playout_mode(tetherly_core::ScreenPlayoutMode::ZeroLatency);

        self.send_screen_control(ControlMsg::SetStreamEncoder {
            codec,
            scale_pct,
            fps,
            profile,
            bitrate_kbps,
            qp_max,
        })
        .await?;

        *self.shared.remote_session_preset.lock().expect("rs_preset") = Some(preset_name.clone());
        Ok(preset_name)
    }

    /// Apply viewer-side overlays (watermark, annotations, laser), present to
    /// the local sink when non-embedded, publish to `/api/v1/screen/frame`, and
    /// append to any active screen recording session.
    pub(super) fn present_and_record_frame(
        &self,
        mut presented_frame: ScreenFrame,
        now_us: u64,
        log_codec_tag: u8,
        first_frame_logged: &mut bool,
    ) {
        {
            let wm_cfg = self.shared.screen_watermark.read().unwrap();
            if wm_cfg.enabled {
                let peer_id_str = self
                    .shared
                    .screen_peer
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "peer".to_string());
                let time_str = format!("{}", now_us / 1_000_000);
                if let Ok(applied) =
                    presented_frame.apply_watermark(&wm_cfg, &peer_id_str, &time_str)
                {
                    if applied {
                        self.shared
                            .screen_watermark_frames
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        }
        {
            let now_ms = now_us / 1_000;
            let annotations = self.shared.screen_annotations.read().unwrap();
            if !annotations.is_empty() {
                let _ = presented_frame.apply_annotations(&annotations, now_ms);
            }
            if let Some(laser) = self.shared.screen_laser_pointer.read().unwrap().as_ref() {
                let _ = presented_frame.apply_laser_pointer(laser);
            }
        }
        if !self
            .shared
            .screen_embedded_viewer
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            let _ = self.shared.screen_sink.present(&presented_frame);
        }
        self.clear_screen_last_error();
        if !*first_frame_logged {
            *first_frame_logged = true;
            let has_nonzero = presented_frame
                .bytes
                .chunks_exact(4)
                .any(|px| px[0] != 0 || px[1] != 0 || px[2] != 0);
            tracing::info!(
                seq = presented_frame.seq,
                codec_tag = log_codec_tag,
                w = presented_frame.rect.w,
                h = presented_frame.rect.h,
                non_zero = has_nonzero,
                "first screen frame decoded and presented"
            );
        }
        self.publish_screen_last_frame(presented_frame.clone());
        if let Ok(mut slot) = self.shared.screen_recording.try_lock() {
            if let Some(sess) = slot.as_mut() {
                if sess.writer.is_none() {
                    let meta =
                        ScreenRecordingMeta::from_frame(&presented_frame, sess.started_at_us);
                    match std::fs::File::create(&sess.path) {
                        Ok(file) => {
                            match ScreenRecordingWriter::new(meta, std::io::BufWriter::new(file)) {
                                Ok(w) => sess.writer = Some(w),
                                Err(e) => {
                                    tracing::warn!(%e, "screen recording header write failed")
                                }
                            }
                        }
                        Err(e) => tracing::warn!(
                            %e,
                            path = %sess.path.display(),
                            "screen recording file create failed"
                        ),
                    }
                }
                if let Some(w) = sess.writer.as_mut() {
                    if w.append(&presented_frame, now_us).is_ok() {
                        sess.frames = sess.frames.saturating_add(1);
                        sess.bytes = sess
                            .bytes
                            .saturating_add(presented_frame.bytes.len() as u64 + 32);
                        sess.last_seq = presented_frame.seq;
                    }
                }
            }
        }
    }

    /// Publish a decoded frame into `screen_last_frame` with a strictly
    /// monotonic generation id so reconnects / seq=0 test frames never stall.
    pub(super) fn publish_screen_last_frame(&self, frame: ScreenFrame) {
        let mut guard = self.shared.screen_last_frame.lock().expect("last_frame");
        *guard = Some(frame);
        self.shared
            .screen_frame_gen
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        drop(guard);
        self.shared.screen_frame_notify.notify_waiters();
    }

    /// Publish an encoded H.264 Annex-B access unit into `screen_last_h264`
    /// with a strictly monotonic generation id for WebCodecs pass-through.
    pub(crate) fn publish_screen_h264_unit(&self, unit: crate::runtime::H264AccessUnit) {
        let mut request_idr = false;
        let idr_snapshot = unit.is_idr.then(|| unit.clone());
        {
            let mut guard = self.shared.screen_last_h264.lock().expect("last_h264");
            let new_gen = self
                .shared
                .screen_h264_gen
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                + 1;
            let dims_changed = guard
                .back()
                .is_some_and(|(_, prev)| prev.width != unit.width || prev.height != unit.height);
            if unit.is_idr {
                guard.clear();
                self.shared
                    .screen_h264_discontinuity
                    .store(false, Ordering::Release);
            } else if dims_changed || guard.len() >= 60 {
                guard.clear();
                self.shared
                    .screen_h264_discontinuity
                    .store(true, Ordering::Release);
                request_idr = true;
            }
            guard.push_back((new_gen, unit));
        }
        if let Some(idr_unit) = idr_snapshot {
            *self
                .shared
                .screen_last_h264_idr
                .lock()
                .expect("last_h264_idr") = Some(idr_unit);
        }
        if request_idr {
            if let Ok(ctl_guard) = self.shared.screen_ctl.try_lock() {
                if let Some(tx) = ctl_guard.as_ref() {
                    let _ = tx.try_send(ControlMsg::KeyframeRequest);
                }
            }
        }
        self.shared.screen_h264_notify.notify_waiters();
    }

    /// Push an externally sourced H.264 Annex-B access unit (such as from an
    /// AirPlay 2 sidecar RTP stream) into the WebCodecs pass-through ring.
    pub(crate) fn push_external_h264_frame(
        &self,
        seq: u64,
        width: u16,
        height: u16,
        is_idr: bool,
        ts_us: u64,
        data: Vec<u8>,
    ) {
        self.shared.screen_last_rx_codec_tag.store(
            tetherly_core::SCREEN_COMPRESS_H264,
            std::sync::atomic::Ordering::Relaxed,
        );
        if let Ok(mut stats) = self.shared.screen_rx_stats.lock() {
            stats.received = stats.received.saturating_add(1);
            stats.bytes = stats.bytes.saturating_add(data.len() as u64);
        }
        self.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
            seq,
            width: width.max(1),
            height: height.max(1),
            is_idr,
            ts_us,
            data,
        });
    }

    fn overlays_suppress_h264(&self) -> bool {
        let watermark_active = self.shared.screen_watermark.read().unwrap().enabled
            || self
                .shared
                .screen_peer_watermark_enforced
                .load(Ordering::Relaxed);
        let annotations_active = !self.shared.screen_annotations.read().unwrap().is_empty();
        let laser_active = self
            .shared
            .screen_laser_pointer
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|l| l.active);
        watermark_active || annotations_active || laser_active
    }

    fn pack_h264_chunk(
        h264_gen: u64,
        unit: &crate::runtime::H264AccessUnit,
        gap_discontinuity: bool,
    ) -> Vec<u8> {
        let mut flags: u32 = if unit.is_idr { 0b11 } else { 0b10 };
        if gap_discontinuity {
            flags |= 0b100;
        }
        let mut out = Vec::with_capacity(36 + unit.data.len());
        out.extend_from_slice(&h264_gen.to_le_bytes());
        out.extend_from_slice(&unit.seq.to_le_bytes());
        out.extend_from_slice(&(unit.width as u32).to_le_bytes());
        out.extend_from_slice(&(unit.height as u32).to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&unit.ts_us.to_le_bytes());
        out.extend_from_slice(&unit.data);
        out
    }

    fn claim_h264_keyframe_request(last_request_ms: &AtomicU64, now_ms: u64) -> bool {
        loop {
            let previous = last_request_ms.load(Ordering::Acquire);
            if previous != 0 && now_ms.saturating_sub(previous) < 500 {
                return false;
            }
            if last_request_ms
                .compare_exchange_weak(previous, now_ms, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }

    fn clear_h264_buffers_for_overlay(&self) {
        self.shared
            .screen_last_h264
            .lock()
            .expect("last_h264")
            .clear();
        *self
            .shared
            .screen_last_h264_idr
            .lock()
            .expect("last_h264_idr") = None;
    }

    /// Wait up to `timeout` for an encoded H.264 Annex-B access unit newer
    /// than `after_gen`, packing `[gen: u64 LE][seq: u64 LE][w: u32 LE][h: u32 LE][flags: u32 LE (bit0=is_idr, bit1=1, bit2=discontinuity)][ts_us: u64 LE][annex_b_bytes]`.
    pub async fn wait_screen_h264_chunk(
        &self,
        after_gen: u64,
        timeout: std::time::Duration,
    ) -> Option<Vec<u8>> {
        if self.overlays_suppress_h264() {
            self.clear_h264_buffers_for_overlay();
            return None;
        }
        let now_mono = self.shared.clock.monotonic_ms().saturating_add(1);
        self.shared
            .screen_h264_consumer_last_ms
            .store(now_mono, Ordering::Release);

        if after_gen == 0 {
            let needs_kf = {
                let guard = self.shared.screen_last_h264.lock().expect("last_h264");
                guard.back().is_none_or(|(_, u)| !u.is_idr)
            };
            if needs_kf
                && Self::claim_h264_keyframe_request(
                    &self.shared.screen_h264_last_keyframe_request_ms,
                    now_mono,
                )
            {
                let _ = self.send_screen_control(ControlMsg::KeyframeRequest).await;
            }
        }

        let take_if_newer = || -> Option<Vec<u8>> {
            if self.overlays_suppress_h264() {
                self.clear_h264_buffers_for_overlay();
                return None;
            }
            let guard = self.shared.screen_last_h264.lock().expect("last_h264");
            if after_gen == 0 {
                if let Some((idr_gen, idr_unit)) = guard.iter().find(|(_, u)| u.is_idr) {
                    if *idr_gen > 0 {
                        self.shared
                            .screen_h264_discontinuity
                            .store(false, Ordering::Release);
                        return Some(Self::pack_h264_chunk(*idr_gen, idr_unit, false));
                    }
                }
                if let Some(cached_idr) = self
                    .shared
                    .screen_last_h264_idr
                    .lock()
                    .expect("last_h264_idr")
                    .clone()
                {
                    let latest_gen = guard
                        .back()
                        .map(|(g, _)| *g)
                        .unwrap_or_else(|| self.shared.screen_h264_gen.load(Ordering::Acquire))
                        .max(1);
                    self.shared
                        .screen_h264_discontinuity
                        .store(false, Ordering::Release);
                    return Some(Self::pack_h264_chunk(latest_gen, &cached_idr, false));
                }
            }
            let (h264_gen, unit) = guard.iter().find(|(g, _)| *g > after_gen)?;
            let h264_gen = *h264_gen;
            if h264_gen == 0 {
                return None;
            }
            let disc = self
                .shared
                .screen_h264_discontinuity
                .swap(false, Ordering::AcqRel);
            let gap_discontinuity = !unit.is_idr
                && (disc
                    || (after_gen > 0 && guard.front().is_some_and(|(fg, _)| *fg > after_gen + 1)));
            Some(Self::pack_h264_chunk(h264_gen, unit, gap_discontinuity))
        };

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.overlays_suppress_h264() {
                self.clear_h264_buffers_for_overlay();
                return None;
            }
            let notified = self.shared.screen_h264_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(pkt) = take_if_newer() {
                self.shared.screen_h264_consumer_last_ms.store(
                    self.shared.clock.monotonic_ms().saturating_add(1),
                    Ordering::Release,
                );
                return Some(pkt);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            if tokio::time::timeout(deadline - now, &mut notified)
                .await
                .is_err()
            {
                let pkt = take_if_newer()?;
                self.shared.screen_h264_consumer_last_ms.store(
                    self.shared.clock.monotonic_ms().saturating_add(1),
                    Ordering::Release,
                );
                return Some(pkt);
            }
        }
    }

    /// Wait up to `timeout` for a viewer-received uncompressed screen frame
    /// newer than `after_seq`, packing `[gen: u64 LE][w: u32 LE][h: u32 LE][RGBA8]`
    /// directly for HTTP / Tauri IPC delivery.
    pub async fn wait_screen_frame_rgba(
        &self,
        after_seq: u64,
        timeout: std::time::Duration,
    ) -> Option<Vec<u8>> {
        self.shared
            .screen_h264_consumer_last_ms
            .store(0, Ordering::Release);
        let take_if_newer = || -> Option<(u64, ScreenFrame)> {
            let guard = self.shared.screen_last_frame.lock().expect("last_frame");
            let frame_gen = self
                .shared
                .screen_frame_gen
                .load(std::sync::atomic::Ordering::Acquire);
            let f = guard.as_ref()?;
            if frame_gen == 0 || frame_gen <= after_seq || f.compressed() {
                return None;
            }
            let expected = (f.rect.w as usize)
                .checked_mul(f.rect.h as usize)?
                .checked_mul(4)?;
            if f.bytes.len() != expected {
                return None;
            }
            Some((frame_gen, f.clone()))
        };

        let pack_rgba_blocking = |frame_gen: u64, f: ScreenFrame| async move {
            tokio::task::spawn_blocking(move || {
                let expected = (f.rect.w as usize) * (f.rect.h as usize) * 4;
                let mut out = Vec::with_capacity(16 + expected);
                out.extend_from_slice(&frame_gen.to_le_bytes());
                out.extend_from_slice(&(f.rect.w as u32).to_le_bytes());
                out.extend_from_slice(&(f.rect.h as u32).to_le_bytes());
                if matches!(f.format, tetherly_core::PixelFormat::Bgra8) {
                    for px in f.bytes.chunks_exact(4) {
                        out.extend_from_slice(&[px[2], px[1], px[0], 255]);
                    }
                } else {
                    for px in f.bytes.chunks_exact(4) {
                        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                }
                out
            })
            .await
            .ok()
        };

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.shared.screen_frame_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some((frame_gen, f)) = take_if_newer() {
                return pack_rgba_blocking(frame_gen, f).await;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            if tokio::time::timeout(deadline - now, &mut notified)
                .await
                .is_err()
            {
                let (frame_gen, f) = take_if_newer()?;
                return pack_rgba_blocking(frame_gen, f).await;
            }
        }
    }

    /// Restore encoder & quality settings mutated by per-session `SetStreamEncoder`
    /// back to configured defaults once the screen server session tears down.
    pub fn reset_screen_encoder_to_cfg(&self) {
        use std::sync::atomic::Ordering;
        let cfg = &self.shared.cfg;
        let default_bps = cfg.screen_bitrate_kbps.saturating_mul(1000);
        if let Some(sel) = &self.shared.screen_encode_codec {
            sel.set_want_h264(cfg.screen_codec_h264);
            sel.set_fps(cfg.screen_fps);
            sel.set_scale_pct(cfg.screen_scale_pct);
            sel.set_bitrate_bps(default_bps);
            sel.set_content_profile(cfg.screen_profile);
            sel.set_qp_range(cfg.screen_qp_min, cfg.screen_qp_max);
        }
        self.shared.screen_source.set_fps(cfg.screen_fps);
        self.shared
            .screen_source
            .set_scale_pct(cfg.screen_scale_pct);
        self.shared.screen_source.set_bitrate_bps(default_bps);
        self.shared
            .screen_source
            .set_content_profile(cfg.screen_profile);
        self.shared
            .screen_source
            .set_qp_range(cfg.screen_qp_min, cfg.screen_qp_max);
        {
            let mut engine = self.shared.screen_engine.lock().expect("screen");
            engine.set_matrix_mode(cfg.screen_matrix_mode);
            engine
                .matrix_coordinator_mut()
                .set_auto_fps(cfg.screen_fps_auto);
            engine
                .matrix_coordinator_mut()
                .set_auto_scale(cfg.screen_scale_auto);
            engine.set_fps(cfg.screen_fps);
            engine.set_scale_pct(cfg.screen_scale_pct);
            engine.set_bitrate_bps(default_bps);
            engine.set_content_profile(cfg.screen_profile);
            engine.set_qp_range(cfg.screen_qp_min, cfg.screen_qp_max);
        }
        self.shared
            .screen_bitrate_applied
            .store(false, Ordering::Relaxed);
        self.shared
            .screen_fps_applied
            .store(false, Ordering::Relaxed);
        self.shared
            .screen_scale_applied
            .store(false, Ordering::Relaxed);
        self.shared
            .screen_profile_applied
            .store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod wave2_track1_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use tetherly_core::{
        ScreenDisplayInfo, ScreenPlayoutMode, ScreenSquelchMode, TrustStore as _, TrustedPeer,
    };

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-w2t1-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn start_test_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = temp_dir(tag);
        let node = Node::start(NodeConfig {
            data_dir: dir.clone(),
            loopback_only: true,
            ui_port: 0,
            ..NodeConfig::default()
        })
        .unwrap();
        (node, dir)
    }

    #[test]
    fn h264_keyframe_request_debounce_is_per_node() {
        let first = AtomicU64::new(0);
        let second = AtomicU64::new(0);

        assert!(Node::claim_h264_keyframe_request(&first, 100));
        assert!(!Node::claim_h264_keyframe_request(&first, 200));
        assert!(Node::claim_h264_keyframe_request(&second, 200));
        assert!(Node::claim_h264_keyframe_request(&first, 600));
    }

    #[test]
    fn squelch_before_encode_skips_compress_and_force_idr() {
        struct CountingCodec {
            compress_calls: AtomicUsize,
            force_idr_calls: AtomicUsize,
        }
        impl ScreenCodec for CountingCodec {
            fn compress(&self, raw: &[u8]) -> Result<Vec<u8>, CoreError> {
                self.compress_calls.fetch_add(1, AtomicOrdering::SeqCst);
                Ok(vec![0xAA; raw.len().clamp(1, 32)])
            }
            fn decompress(
                &self,
                compressed: &[u8],
                expected_len: usize,
            ) -> Result<Vec<u8>, CoreError> {
                let _ = compressed;
                Ok(vec![0u8; expected_len])
            }
            fn wire_tag(&self) -> u8 {
                tetherly_core::SCREEN_COMPRESS_H264
            }
            fn force_idr(&self) {
                self.force_idr_calls.fetch_add(1, AtomicOrdering::SeqCst);
            }
        }

        let (node, dir) = start_test_node("squelch");
        let counting = Arc::new(CountingCodec {
            compress_calls: AtomicUsize::new(0),
            force_idr_calls: AtomicUsize::new(0),
        });
        node.set_screen_full_frame_codec_for_test(Some(counting.clone()));
        node.screen_set_squelch_mode(ScreenSquelchMode::Aggressive);
        {
            let now_us = node.shared.clock.unix_us();
            let mut engine = node.shared.screen_engine.lock().unwrap();
            engine.allow();
            let _ = engine.on_control_with_time(ControlMsg::Start, now_us);
        }

        let rect = tetherly_core::ScreenRect::new(0, 0, 16, 16).unwrap();
        let frame1 = ScreenFrame::raw(
            1,
            rect,
            tetherly_core::PixelFormat::Bgra8,
            vec![7u8; 16 * 16 * 4],
        )
        .unwrap();
        let now1 = node.shared.clock.unix_us();
        let out1 = Node::encode_pump_outbound(
            &node.shared,
            frame1,
            now1,
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .unwrap();
        assert!(out1.is_some(), "initial dirty frame must encode and send");
        assert_eq!(counting.compress_calls.load(AtomicOrdering::SeqCst), 1);

        // Advance past Aggressive squelch threshold (150ms) and push identical frame.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let frame2 = ScreenFrame::raw(
            2,
            rect,
            tetherly_core::PixelFormat::Bgra8,
            vec![7u8; 16 * 16 * 4],
        )
        .unwrap();
        let now2 = node.shared.clock.unix_us();
        let out2 = Node::encode_pump_outbound(
            &node.shared,
            frame2,
            now2,
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .unwrap();
        assert!(
            out2.is_none(),
            "static frame past squelch threshold must skip"
        );
        assert!(
            node.screen_stats().squelched_frames > 0,
            "evaluate_squelch must update ScreenStats.squelched_frames"
        );
        assert_eq!(
            counting.compress_calls.load(AtomicOrdering::SeqCst),
            1,
            "squelched static frame must not invoke compress_frame"
        );
        assert_eq!(
            counting.force_idr_calls.load(AtomicOrdering::SeqCst),
            0,
            "squelched static frame must not call force_idr"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wait_screen_h264_chunk_packs_and_triggers_keyframe_request() {
        let (node, dir) = start_test_node("h264-chunk");

        let (ctl_tx, mut ctl_rx) = mpsc::channel::<ControlMsg>(8);
        *node.shared.screen_ctl.lock().await = Some(ctl_tx);

        // Absent cache + after_gen=0 triggers KeyframeRequest and updates consumer timestamp.
        let empty = node
            .wait_screen_h264_chunk(0, std::time::Duration::from_millis(10))
            .await;
        assert!(empty.is_none());
        assert!(
            node.shared
                .screen_h264_consumer_last_ms
                .load(Ordering::Acquire)
                > 0
        );
        assert!(matches!(ctl_rx.try_recv(), Ok(ControlMsg::KeyframeRequest)));

        // Publish non-IDR unit.
        assert!(!h264_annex_b_is_idr(&[0, 0, 0, 1, 0x41, 1, 2, 3]));
        node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
            seq: 42,
            width: 1280,
            height: 720,
            is_idr: false,
            ts_us: 987_654,
            data: vec![0, 0, 0, 1, 0x41, 1, 2, 3],
        });
        let pkt1 = node
            .wait_screen_h264_chunk(0, std::time::Duration::from_millis(50))
            .await
            .expect("h264 chunk 1");
        assert_eq!(u64::from_le_bytes(pkt1[0..8].try_into().unwrap()), 1);
        assert_eq!(u64::from_le_bytes(pkt1[8..16].try_into().unwrap()), 42);
        assert_eq!(u32::from_le_bytes(pkt1[16..20].try_into().unwrap()), 1280);
        assert_eq!(u32::from_le_bytes(pkt1[20..24].try_into().unwrap()), 720);
        assert_eq!(u32::from_le_bytes(pkt1[24..28].try_into().unwrap()), 0b10);
        assert_eq!(
            u64::from_le_bytes(pkt1[28..36].try_into().unwrap()),
            987_654
        );
        assert_eq!(&pkt1[36..], &[0, 0, 0, 1, 0x41, 1, 2, 3]);

        // Publish IDR unit (SPS + IDR) and wait after gen=1.
        let idr_bytes = vec![0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x65, 9];
        assert!(h264_annex_b_is_idr(&idr_bytes));
        node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
            seq: 43,
            width: 1280,
            height: 720,
            is_idr: true,
            ts_us: 999_000,
            data: idr_bytes.clone(),
        });
        let pkt2 = node
            .wait_screen_h264_chunk(1, std::time::Duration::from_millis(50))
            .await
            .expect("h264 chunk 2");
        assert_eq!(u64::from_le_bytes(pkt2[0..8].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(pkt2[24..28].try_into().unwrap()), 0b11);
        assert_eq!(&pkt2[36..], idr_bytes.as_slice());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn zerolatency_immediate_playout_records_frames() {
        let (node, dir) = start_test_node("zl-rec");
        node.screen_set_playout_mode(ScreenPlayoutMode::ZeroLatency);
        node.shared
            .screen_embedded_viewer
            .store(true, Ordering::Relaxed);

        let rec_path = dir.join("capture.trec");
        let rep_start = node
            .screen_start_recording(Some(rec_path.to_string_lossy().into_owned()))
            .await
            .unwrap();
        assert!(rep_start.active);

        let rect = tetherly_core::ScreenRect::new(0, 0, 8, 8).unwrap();
        let frame = ScreenFrame::raw(
            1,
            rect,
            tetherly_core::PixelFormat::Bgra8,
            vec![9u8; 8 * 8 * 4],
        )
        .unwrap();
        let mut receiver = ScreenReceiver::with_playout_mode(ScreenPlayoutMode::ZeroLatency);
        let now_us = node.shared.clock.unix_us();
        let ack = receiver.apply(&frame).unwrap();
        assert_eq!(ack, Some(1));
        receiver.push_playout(frame, now_us);

        let mut first_logged = false;
        let mut played = 0u64;
        while let ScreenPlayoutAction::Play(ready) = receiver.pop_playout(now_us) {
            let tag = ready.codec_tag;
            node.present_and_record_frame(ready, now_us, tag, &mut first_logged);
            played += 1;
        }
        assert_eq!(played, 1, "ZeroLatency must emit frame immediately");
        assert_eq!(node.screen_recording_report().frames_recorded, 1);

        let rep_stop = node.screen_stop_recording().await.unwrap();
        assert!(!rep_stop.active);
        assert!(std::fs::metadata(&rec_path).unwrap().len() > 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn presets_include_auto_and_zerolatency_upgrades() {
        let (node, dir) = start_test_node("presets");
        let (ctl_tx, mut ctl_rx) = mpsc::channel::<ControlMsg>(8);
        *node.shared.screen_ctl.lock().await = Some(ctl_tx);

        // "auto" preset -> ZeroLatency + (2, 100, 60, 2, 6000, 30)
        let applied = node
            .screen_apply_remote_preset(&tetherly_api::RemoteSessionPresetRequest {
                preset: Some("auto".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(applied, "auto");
        assert_eq!(node.screen_playout_mode(), ScreenPlayoutMode::ZeroLatency);
        assert_eq!(
            ctl_rx.try_recv().unwrap(),
            ControlMsg::SetStreamEncoder {
                codec: 2,
                scale_pct: 100,
                fps: 60,
                profile: 2,
                bitrate_kbps: 6000,
                qp_max: 30,
            }
        );

        // "smooth" -> 30 FPS / 1500 kbps / ZeroLatency
        node.screen_apply_remote_preset(&tetherly_api::RemoteSessionPresetRequest {
            preset: Some("smooth".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(
            ctl_rx.try_recv().unwrap(),
            ControlMsg::SetStreamEncoder {
                codec: 2,
                scale_pct: 75,
                fps: 30,
                profile: 2,
                bitrate_kbps: 1500,
                qp_max: 40,
            }
        );

        // "balanced" -> 30 FPS / 2500 kbps / ZeroLatency
        node.screen_apply_remote_preset(&tetherly_api::RemoteSessionPresetRequest {
            preset: Some("balanced".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(
            ctl_rx.try_recv().unwrap(),
            ControlMsg::SetStreamEncoder {
                codec: 2,
                scale_pct: 100,
                fps: 30,
                profile: 1,
                bitrate_kbps: 2500,
                qp_max: 34,
            }
        );

        // "sharp" -> ZeroLatency
        node.screen_apply_remote_preset(&tetherly_api::RemoteSessionPresetRequest {
            preset: Some("sharp".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(node.screen_playout_mode(), ScreenPlayoutMode::ZeroLatency);
        let _ = ctl_rx.try_recv();

        // Unknown preset error mentions "auto"
        let err = node
            .screen_apply_remote_preset(&tetherly_api::RemoteSessionPresetRequest {
                preset: Some("nonexistent".into()),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("auto|"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn type_screen_displays_syncs_remote_displays_and_switch() {
        let (host, dir_h) = start_test_node("disp-host");
        let (viewer, dir_v) = start_test_node("disp-viewer");

        let host_displays = vec![
            ScreenDisplayInfo::new(0, "Host Primary", 2560, 1440, 100, true, false),
            ScreenDisplayInfo::new(1, "Host Secondary", 1920, 1080, 100, false, false),
        ];
        host.screen_set_displays(host_displays);
        host.screen_allow();

        // Establish trust between host and viewer.
        host.shared
            .trust
            .lock()
            .unwrap()
            .put(TrustedPeer {
                device_id: viewer.identity().device_id().clone(),
                id_pk: *viewer.identity().id_pk(),
                n_pk: *viewer.identity().n_pk(),
                alias: "viewer".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
        viewer
            .shared
            .trust
            .lock()
            .unwrap()
            .put(TrustedPeer {
                device_id: host.identity().device_id().clone(),
                id_pk: *host.identity().id_pk(),
                n_pk: *host.identity().n_pk(),
                alias: "host".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        host.shared.live.lock().unwrap().insert(
            viewer.identity().device_id().clone(),
            crate::runtime::LivePeer {
                device_id: viewer.identity().device_id().clone(),
                name: "viewer".into(),
                platform: "windows".into(),
                addr,
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: None,
                screen_port: None,
                caps: vec![tetherly_core::SCREEN_DISPLAYS_CAP.to_string()],
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 1,
            },
        );

        let host_handle = host.clone_handle();
        let accept_task = tokio::spawn(async move {
            let (stream, peer_addr) = listener.accept().await.unwrap();
            host_handle.accept_screen(stream, peer_addr).await.unwrap();
        });

        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let _ = stream.set_nodelay(true);
        let mut cfg = viewer.session_config_inner(true);
        cfg.pin = None;
        cfg.screen_only = true;
        let sess = dial_session(stream, addr, &cfg).await.unwrap();
        viewer.attach_screen_client(sess).await;
        accept_task.await.unwrap();

        // Before TYPE_SCREEN_DISPLAYS arrives, switching display 1 forwards directly without failing locally.
        let early_sw = viewer.screen_switch_display(1).await.unwrap();
        assert_eq!(early_sw.active_display_id, 1);

        // Now start streaming -> host sends TYPE_SCREEN_DISPLAYS.
        viewer.screen_start().await.unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let rep = viewer.screen_display_report();
            if rep.displays.len() == 2 && rep.displays[1].title == "Host Secondary" {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("timed out waiting for remote displays sync: {rep:?}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        // Switching to a valid remote display succeeds and updates host.
        let sw_ok = viewer.screen_switch_display(0).await.unwrap();
        assert_eq!(sw_ok.active_display_id, 0);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while host.screen_active_display_id() != 0 {
            if tokio::time::Instant::now() >= deadline {
                panic!("host did not switch back to display 0");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // Switching to a non-existent remote display is rejected.
        let sw_err = viewer.screen_switch_display(9).await.unwrap_err();
        assert!(sw_err.to_string().contains("not found"), "{sw_err}");

        // Stopping clears remote displays on disconnect.
        viewer.screen_stop_reported().await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while viewer
            .shared
            .screen_remote_displays
            .lock()
            .unwrap()
            .is_some()
        {
            if tokio::time::Instant::now() >= deadline {
                panic!("screen_remote_displays was not cleared on disconnect");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        host.shutdown();
        viewer.shutdown();
        let _ = std::fs::remove_dir_all(&dir_h);
        let _ = std::fs::remove_dir_all(&dir_v);
    }

    #[tokio::test]
    async fn h264_fifo_ring_overflow_sets_discontinuity_and_requests_keyframe() {
        let (node, dir) = start_test_node("h264-ring");
        let (ctl_tx, mut ctl_rx) = mpsc::channel::<ControlMsg>(8);
        *node.shared.screen_ctl.lock().await = Some(ctl_tx);

        // Publish 60 P-frames (ring capacity 60).
        for seq in 1..=60u64 {
            node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
                seq,
                width: 640,
                height: 360,
                is_idr: false,
                ts_us: seq * 1000,
                data: vec![0, 0, 0, 1, 0x41, seq as u8],
            });
        }
        assert!(
            !node
                .shared
                .screen_h264_discontinuity
                .load(Ordering::Acquire),
            "60 frames fit in ring without discontinuity"
        );
        assert!(ctl_rx.try_recv().is_err());

        // 61st P-frame overflows ring -> clears queue, flags discontinuity, requests IDR.
        node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
            seq: 61,
            width: 640,
            height: 360,
            is_idr: false,
            ts_us: 61_000,
            data: vec![0, 0, 0, 1, 0x41, 61],
        });
        assert!(matches!(ctl_rx.try_recv(), Ok(ControlMsg::KeyframeRequest)));

        let pkt = node
            .wait_screen_h264_chunk(5, std::time::Duration::from_millis(50))
            .await
            .expect("chunk after overflow");
        let flags = u32::from_le_bytes(pkt[24..28].try_into().unwrap());
        assert_eq!(flags, 0b110, "expected is_h264 + discontinuity bit2=4");

        // Subsequent IDR resolves discontinuity cleanly (bit2 cleared).
        node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
            seq: 62,
            width: 640,
            height: 360,
            is_idr: true,
            ts_us: 62_000,
            data: vec![0, 0, 0, 1, 0x65, 62],
        });
        let idr_pkt = node
            .wait_screen_h264_chunk(61, std::time::Duration::from_millis(50))
            .await
            .expect("idr chunk");
        let idr_flags = u32::from_le_bytes(idr_pkt[24..28].try_into().unwrap());
        assert_eq!(idr_flags, 0b11);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cold_viewer_receives_cached_idr_after_60_frame_ring_overflow() {
        let (node, dir) = start_test_node("h264-idr-cache");

        // Publish 1 opening IDR followed by 65 P-frames (ring capacity 60 overflows).
        let idr_bytes = vec![0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x65, 0x88];
        node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
            seq: 1,
            width: 1080,
            height: 1920,
            is_idr: true,
            ts_us: 1000,
            data: idr_bytes.clone(),
        });
        for seq in 2..=66u64 {
            node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
                seq,
                width: 1080,
                height: 1920,
                is_idr: false,
                ts_us: seq * 1000,
                data: vec![0, 0, 0, 1, 0x41, seq as u8],
            });
        }

        // Cold viewer attaches with after_gen=0 and NO screen_ctl -> receives cached IDR immediately.
        let pkt = node
            .wait_screen_h264_chunk(0, std::time::Duration::from_millis(20))
            .await
            .expect("cached IDR must be returned immediately");
        assert_eq!(u32::from_le_bytes(pkt[16..20].try_into().unwrap()), 1080);
        assert_eq!(u32::from_le_bytes(pkt[20..24].try_into().unwrap()), 1920);
        assert_eq!(u32::from_le_bytes(pkt[24..28].try_into().unwrap()), 0b11);
        assert_eq!(&pkt[36..], idr_bytes.as_slice());

        // clear_viewer_frame_buffers clears cached IDR as well.
        node.clear_viewer_frame_buffers();
        assert!(node
            .wait_screen_h264_chunk(0, std::time::Duration::from_millis(20))
            .await
            .is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wait_screen_h264_chunk_suppressed_by_overlays_and_rgba_resets_consumer() {
        let (node, dir) = start_test_node("h264-overlay");
        node.set_screen_peer_watermark_enforced_for_test(true);
        node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
            seq: 1,
            width: 320,
            height: 240,
            is_idr: true,
            ts_us: 1000,
            data: vec![0, 0, 0, 1, 0x65, 1],
        });

        // Overlay active -> returns None, does NOT touch screen_h264_consumer_last_ms, clears queue.
        let chunk = node
            .wait_screen_h264_chunk(0, std::time::Duration::from_millis(20))
            .await;
        assert!(chunk.is_none());
        assert_eq!(
            node.shared
                .screen_h264_consumer_last_ms
                .load(Ordering::Acquire),
            0
        );
        assert!(node.shared.screen_last_h264.lock().unwrap().is_empty());

        // Clear overlay -> H264 chunk succeeds and sets consumer timestamp.
        node.set_screen_peer_watermark_enforced_for_test(false);
        node.publish_screen_h264_unit(crate::runtime::H264AccessUnit {
            seq: 2,
            width: 320,
            height: 240,
            is_idr: true,
            ts_us: 2000,
            data: vec![0, 0, 0, 1, 0x65, 2],
        });
        assert!(node
            .wait_screen_h264_chunk(0, std::time::Duration::from_millis(50))
            .await
            .is_some());
        assert!(
            node.shared
                .screen_h264_consumer_last_ms
                .load(Ordering::Acquire)
                > 0
        );

        // Calling wait_screen_frame_rgba resets screen_h264_consumer_last_ms to 0 immediately.
        let _ = node
            .wait_screen_frame_rgba(0, std::time::Duration::from_millis(5))
            .await;
        assert_eq!(
            node.shared
                .screen_h264_consumer_last_ms
                .load(Ordering::Acquire),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screen_pacing_sleep_duration_tracks_fps_and_idle() {
        let (node, dir) = start_test_node("pacing-sleep");
        assert_eq!(
            node.screen_pacing_sleep_duration(),
            std::time::Duration::from_millis(50)
        );
        {
            let now_us = node.shared.clock.unix_us();
            let mut engine = node.shared.screen_engine.lock().unwrap();
            engine.allow();
            let _ = engine.on_control_with_time(ControlMsg::Start, now_us);
            engine.set_fps(60);
            engine.consume_pacing(now_us);
        }
        let d60 = node.screen_pacing_sleep_duration();
        assert!(
            d60 >= std::time::Duration::from_millis(1)
                && d60 <= std::time::Duration::from_millis(17),
            "60fps pacing sleep out of range: {d60:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn remote_viewer_screen_displays_never_falls_back_to_local_and_ignores_unknown_frames() {
        let (host, dir_h) = start_test_node("compat-host");
        let (viewer, dir_v) = start_test_node("compat-viewer");

        host.screen_set_displays(vec![ScreenDisplayInfo::new(
            0,
            "Host Only",
            1920,
            1080,
            100,
            true,
            false,
        )]);
        host.screen_allow();
        viewer.screen_set_displays(vec![ScreenDisplayInfo::new(
            0,
            "Viewer Local",
            800,
            600,
            100,
            true,
            false,
        )]);

        host.shared
            .trust
            .lock()
            .unwrap()
            .put(TrustedPeer {
                device_id: viewer.identity().device_id().clone(),
                id_pk: *viewer.identity().id_pk(),
                n_pk: *viewer.identity().n_pk(),
                alias: "viewer".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
        viewer
            .shared
            .trust
            .lock()
            .unwrap()
            .put(TrustedPeer {
                device_id: host.identity().device_id().clone(),
                id_pk: *host.identity().id_pk(),
                n_pk: *host.identity().n_pk(),
                alias: "host".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Notice: host does NOT have SCREEN_DISPLAYS_CAP for viewer in host.shared.live (legacy peer).
        let host_handle = host.clone_handle();
        let accept_task = tokio::spawn(async move {
            let (stream, peer_addr) = listener.accept().await.unwrap();
            host_handle.accept_screen(stream, peer_addr).await.unwrap();
        });
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let _ = stream.set_nodelay(true);
        let mut cfg = viewer.session_config_inner(true);
        cfg.pin = None;
        cfg.screen_only = true;
        let sess = dial_session(stream, addr, &cfg).await.unwrap();
        viewer.attach_screen_client(sess).await;
        accept_task.await.unwrap();

        // While connected as remote viewer before any TYPE_SCREEN_DISPLAYS arrives,
        // viewer.screen_displays() must return empty (never Viewer Local!).
        assert!(viewer.screen_displays().is_empty());

        viewer.screen_start().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            viewer.screen_displays().is_empty(),
            "legacy peer without screendisplays=1 must not receive TYPE_SCREEN_DISPLAYS"
        );

        // Sending an unknown optional frame type from host must be ignored cleanly without closing viewer.
        let unknown = InnerFrame {
            ty: 0x05FF,
            flags: 0,
            msg_id: 0,
            payload: vec![1, 2, 3],
        };
        host.send_screen_frame_raw(unknown).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            viewer.screen_channel_open().await,
            "unknown non-FLAG_MUST_UNDERSTAND frame must not close viewer channel"
        );

        let _ = viewer.screen_stop_reported().await;
        let _ = std::fs::remove_dir_all(&dir_h);
        let _ = std::fs::remove_dir_all(&dir_v);
    }

    #[tokio::test]
    async fn attach_screen_server_replacement_closes_previous_audio_slot_and_exits() {
        let (host, dir_h) = start_test_node("srv-repl-host");
        let (viewer1, dir_v1) = start_test_node("srv-repl-v1");
        let (viewer2, dir_v2) = start_test_node("srv-repl-v2");

        for (v, alias) in [(&viewer1, "v1"), (&viewer2, "v2")] {
            host.shared
                .trust
                .lock()
                .unwrap()
                .put(TrustedPeer {
                    device_id: v.identity().device_id().clone(),
                    id_pk: *v.identity().id_pk(),
                    n_pk: *v.identity().n_pk(),
                    alias: alias.into(),
                    paired_at: 1,
                    revoked: false,
                })
                .unwrap();
            v.shared
                .trust
                .lock()
                .unwrap()
                .put(TrustedPeer {
                    device_id: host.identity().device_id().clone(),
                    id_pk: *host.identity().id_pk(),
                    n_pk: *host.identity().n_pk(),
                    alias: "host".into(),
                    paired_at: 1,
                    revoked: false,
                })
                .unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let dial_and_attach = |viewer: &Node| {
            let mut cfg = viewer.session_config_inner(true);
            cfg.pin = None;
            cfg.screen_only = true;
            async move {
                let s = tokio::net::TcpStream::connect(addr).await.unwrap();
                let _ = s.set_nodelay(true);
                dial_session(s, addr, &cfg).await.unwrap()
            }
        };

        let host_h = host.clone_handle();
        let accept1 = tokio::spawn(async move {
            let (s, p) = listener.accept().await.unwrap();
            host_h.accept_screen(s, p).await.unwrap();
            listener
        });
        let mut sess1_client = dial_and_attach(&viewer1).await;
        let listener = accept1.await.unwrap();

        // Grab a weak handle to session 1's outbound channel without retaining a strong ref.
        let weak_out1 = host
            .shared
            .screen_out
            .lock()
            .await
            .as_ref()
            .expect("session 1 screen_out")
            .downgrade();
        assert!(weak_out1.upgrade().is_some());

        // Replace session 1 with session 2 while viewer1's TCP connection stays open and idle.
        let host_h = host.clone_handle();
        let accept2 = tokio::spawn(async move {
            let (s, p) = listener.accept().await.unwrap();
            host_h.accept_screen(s, p).await.unwrap();
        });
        let _sess2_client = dial_and_attach(&viewer2).await;
        accept2.await.unwrap();

        assert!(
            weak_out1.upgrade().is_none(),
            "replaced session's audio_tx_slot must not retain a strong mpsc::Sender"
        );
        let closed =
            tokio::time::timeout(std::time::Duration::from_secs(2), sess1_client.recv_inner())
                .await
                .expect("replaced server session must exit promptly when outbound channel closes");
        assert!(
            closed.is_err(),
            "session 1 peer should observe EOF once session 1 exits: {closed:?}"
        );

        let _ = std::fs::remove_dir_all(&dir_h);
        let _ = std::fs::remove_dir_all(&dir_v1);
        let _ = std::fs::remove_dir_all(&dir_v2);
    }

    #[tokio::test]
    async fn tile_cache_receiver_bounds_and_shrink_on_reset() {
        let (node, dir) = start_test_node("tile-cache-bounds");

        // Insert path rejects cache_id >= max_entries (and caps at SCREEN_TILE_CACHE_MAX_ENTRIES).
        let mut vec_rx: Vec<Option<Vec<u8>>> = Vec::new();
        assert!(Node::insert_receiver_tile_cache(
            &mut vec_rx,
            127,
            128,
            vec![1, 2, 3],
        ));
        assert_eq!(vec_rx.len(), 128);
        assert!(!Node::insert_receiver_tile_cache(
            &mut vec_rx,
            128,
            128,
            vec![4, 5, 6],
        ));
        assert_eq!(vec_rx.len(), 128);
        assert!(!Node::insert_receiver_tile_cache(
            &mut vec_rx,
            tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES,
            u16::MAX,
            vec![7],
        ));
        assert!(!Node::insert_receiver_tile_cache(
            &mut vec_rx,
            u16::MAX,
            u16::MAX,
            vec![8],
        ));
        assert!(vec_rx.len() <= tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES as usize);

        // Peak allocation shrinks on apply_reset_screen_tile_cache_mode and reset_screen_frame_buffers.
        node.apply_set_screen_tile_cache_mode(true, tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES);
        let peak_cap = {
            let rx = node.shared.screen_tile_cache_receiver.lock().unwrap();
            assert_eq!(
                rx.len(),
                tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES as usize
            );
            rx.capacity()
        };
        assert!(peak_cap >= tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES as usize);

        node.apply_reset_screen_tile_cache_mode();
        {
            let rx = node.shared.screen_tile_cache_receiver.lock().unwrap();
            assert_eq!(
                rx.len(),
                tetherly_core::SCREEN_TILE_CACHE_DEFAULT_MAX_ENTRIES as usize
            );
            assert!(
                rx.capacity() < peak_cap,
                "capacity must shrink on ResetScreenTileCacheMode (peak={peak_cap}, after={})",
                rx.capacity()
            );
            assert!(
                rx.capacity() <= tetherly_core::SCREEN_TILE_CACHE_DEFAULT_MAX_ENTRIES as usize,
                "capacity {} exceeded default bound",
                rx.capacity()
            );
        }

        node.apply_set_screen_tile_cache_mode(true, tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES);
        node.reset_screen_frame_buffers();
        {
            let rx = node.shared.screen_tile_cache_receiver.lock().unwrap();
            assert!(rx.is_empty());
            assert_eq!(rx.capacity(), 0);
        }

        // Wire path: oversized cache_id on SCREEN_COMPRESS_TILE_CACHE requests recovery without growing cache.
        let (host, dir_h, viewer, dir_v) = attach_loopback_host_viewer("tile-wire").await;

        let rect = tetherly_core::ScreenRect::new(0, 0, 64, 64).unwrap();
        let keyframe = ScreenFrame::raw(
            1,
            rect,
            tetherly_core::PixelFormat::Rgba8,
            vec![1u8; 64 * 64 * 4],
        )
        .unwrap();
        for f in keyframe.to_frames().unwrap() {
            host.send_screen_frame_raw(f).await.unwrap();
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while viewer.screen_rx_stats().received < 1 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let malformed = ScreenFrame::encode_tile_cache(
            2,
            rect,
            tetherly_core::PixelFormat::Rgba8,
            64,
            1,
            &[tetherly_core::CachedTileEntry {
                index: 0,
                x: 0,
                y: 0,
                w: 64,
                h: 64,
                cache_hit: false,
                cache_id: tetherly_core::SCREEN_TILE_CACHE_MAX_ENTRIES,
                data: vec![2u8; 64 * 64 * 4],
            }],
        );
        for f in malformed.to_frames().unwrap() {
            host.send_screen_frame_raw(f).await.unwrap();
        }
        let follow_up = ScreenFrame::raw(
            3,
            rect,
            tetherly_core::PixelFormat::Rgba8,
            vec![3u8; 64 * 64 * 4],
        )
        .unwrap();
        for f in follow_up.to_frames().unwrap() {
            host.send_screen_frame_raw(f).await.unwrap();
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while viewer.screen_rx_stats().received < 2 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(viewer.screen_rx_stats().received, 2);
        assert_eq!(
            viewer
                .shared
                .screen_tile_cache_receiver
                .lock()
                .unwrap()
                .len(),
            tetherly_core::SCREEN_TILE_CACHE_DEFAULT_MAX_ENTRIES as usize
        );

        let _ = viewer.screen_stop_reported().await;
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir_h);
        let _ = std::fs::remove_dir_all(&dir_v);
    }

    async fn attach_loopback_host_viewer(
        tag: &str,
    ) -> (Node, std::path::PathBuf, Node, std::path::PathBuf) {
        let (host, dir_h) = start_test_node(&format!("{tag}-host"));
        let (viewer, dir_v) = start_test_node(&format!("{tag}-viewer"));
        host.shared
            .trust
            .lock()
            .unwrap()
            .put(TrustedPeer {
                device_id: viewer.identity().device_id().clone(),
                id_pk: *viewer.identity().id_pk(),
                n_pk: *viewer.identity().n_pk(),
                alias: "viewer".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
        viewer
            .shared
            .trust
            .lock()
            .unwrap()
            .put(TrustedPeer {
                device_id: host.identity().device_id().clone(),
                id_pk: *host.identity().id_pk(),
                n_pk: *host.identity().n_pk(),
                alias: "host".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let host_h = host.clone_handle();
        let accept_task = tokio::spawn(async move {
            let (s, p) = listener.accept().await.unwrap();
            host_h.accept_screen(s, p).await.unwrap();
        });
        let s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let _ = s.set_nodelay(true);
        let mut cfg = viewer.session_config_inner(true);
        cfg.pin = None;
        cfg.screen_only = true;
        let sess = dial_session(s, addr, &cfg).await.unwrap();
        viewer.attach_screen_client(sess).await;
        accept_task.await.unwrap();
        (host, dir_h, viewer, dir_v)
    }

    #[tokio::test]
    async fn idle_screen_client_avoids_polling_mode_mutexes_and_handles_audio_spawn_blocking() {
        assert!(!Node::client_playout_tick_active(None, 0, false));
        assert!(Node::client_playout_tick_active(
            Some((1_000, false)),
            0,
            false
        ));
        assert!(Node::client_playout_tick_active(None, 1, false));
        assert!(Node::client_playout_tick_active(None, 0, true));

        let (_host, dir_h, viewer, dir_v) = attach_loopback_host_viewer("idle-tick").await;

        // While idle (no stream/playout active), playout_ticker must not overwrite screen_tuning_stats.
        viewer
            .shared
            .screen_tuning_stats
            .lock()
            .unwrap()
            .actions_applied = 777;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            viewer
                .shared
                .screen_tuning_stats
                .lock()
                .unwrap()
                .actions_applied,
            777,
            "idle attach_screen_client must not run tight 5ms polling across mode/stats mutexes"
        );

        // Audio player init uses spawn_blocking and accepts frames cleanly.
        let mut player = None;
        let audio_frame = tetherly_core::ScreenAudioFrame {
            seq: 1,
            pts_us: 20_000,
            sample_rate: 48_000,
            channels: 2,
            codec: tetherly_core::AUDIO_CODEC_PCM_S16LE,
            pcm: vec![0u8; 3840],
        }
        .to_frame()
        .unwrap();
        Node::handle_inbound_screen_audio(&viewer, &audio_frame, &mut player).await;
        assert!(player.is_some());
        assert_eq!(viewer.remote_session_audio_status().frames_rx, 1);

        let _ = viewer.screen_stop_reported().await;
        let _ = std::fs::remove_dir_all(&dir_h);
        let _ = std::fs::remove_dir_all(&dir_v);
    }

    #[tokio::test]
    async fn attach_screen_client_clears_remote_displays_before_slow_audio_drop_finishes() {
        struct SlowAudioDrop {
            entered_tx: Option<std::sync::mpsc::Sender<()>>,
            release_rx: Option<std::sync::mpsc::Receiver<()>>,
        }

        impl Drop for SlowAudioDrop {
            fn drop(&mut self) {
                if let Some(tx) = self.entered_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release_rx.take() {
                    let _ = rx.recv();
                }
            }
        }

        let (viewer, dir_v) = start_test_node("slow-audio-drop");
        let peer_id = DeviceId::from_id_pk(&[88u8; 32]);
        let my_client_gen = viewer
            .shared
            .screen_session_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let (ctl_tx, _ctl_rx) = mpsc::channel::<ControlMsg>(4);
        let (client_frame_tx, _client_frame_rx) = mpsc::channel::<InnerFrame>(4);
        *viewer.shared.screen_ctl.lock().await = Some(ctl_tx);
        *viewer.shared.screen_client_out.lock().await = Some(client_frame_tx);
        *viewer.shared.screen_peer.lock().expect("screen_peer") = Some(peer_id.clone());
        *viewer
            .shared
            .screen_remote_displays
            .lock()
            .expect("remote_displays") = Some((
            1,
            vec![ScreenDisplayInfo::new(
                1, "Remote", 1920, 1080, 100, true, false,
            )],
        ));

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let slow_audio = SlowAudioDrop {
            entered_tx: Some(entered_tx),
            release_rx: Some(release_rx),
        };
        let mut receiver =
            ScreenReceiver::with_playout_mode(tetherly_core::ScreenPlayoutMode::Adaptive);

        let viewer_handle = viewer.clone_handle();
        let peer_clone = peer_id.clone();
        let teardown_task = tokio::spawn(async move {
            viewer_handle
                .teardown_screen_client_session(
                    &peer_clone,
                    "recv_error",
                    my_client_gen,
                    &mut receiver,
                    Some(slow_audio),
                )
                .await;
        });

        tokio::task::spawn_blocking(move || {
            entered_rx.recv().expect("slow audio drop must enter");
        })
        .await
        .unwrap();

        // While the slow audio player drop is still blocked, screen_registration
        // must already be released and remote displays/peer/channels cleared.
        assert!(
            viewer.shared.screen_registration.try_lock().is_ok(),
            "screen_registration must be released before slow audio drop"
        );
        assert!(
            viewer
                .shared
                .screen_remote_displays
                .lock()
                .expect("remote_displays")
                .is_none(),
            "screen_remote_displays must be cleared before slow audio drop finishes"
        );
        assert!(viewer
            .shared
            .screen_peer
            .lock()
            .expect("screen_peer")
            .is_none());
        assert!(viewer.shared.screen_ctl.lock().await.is_none());
        assert!(viewer.shared.screen_client_out.lock().await.is_none());

        let _ = release_tx.send(());
        teardown_task.await.unwrap();
        viewer.shutdown();
        let _ = std::fs::remove_dir_all(&dir_v);
    }

    async fn setup_paired_screen_session(
        tag: &str,
        host_caps: Vec<String>,
        viewer_caps: Vec<String>,
    ) -> (Node, std::path::PathBuf, Node, std::path::PathBuf) {
        let (host, dir_h) = start_test_node(&format!("{tag}-host"));
        let (viewer, dir_v) = start_test_node(&format!("{tag}-viewer"));
        host.shared
            .trust
            .lock()
            .unwrap()
            .put(TrustedPeer {
                device_id: viewer.identity().device_id().clone(),
                id_pk: *viewer.identity().id_pk(),
                n_pk: *viewer.identity().n_pk(),
                alias: "viewer".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
        viewer
            .shared
            .trust
            .lock()
            .unwrap()
            .put(TrustedPeer {
                device_id: host.identity().device_id().clone(),
                id_pk: *host.identity().id_pk(),
                n_pk: *host.identity().n_pk(),
                alias: "host".into(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        host.shared.live.lock().unwrap().insert(
            viewer.identity().device_id().clone(),
            crate::runtime::LivePeer {
                device_id: viewer.identity().device_id().clone(),
                name: "viewer".into(),
                platform: "windows".into(),
                addr,
                handshake_hash: [0u8; 32],
                file_port: None,
                input_port: None,
                screen_port: None,
                caps: viewer_caps.clone(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 1,
            },
        );
        let _ = host_caps;

        let host_handle = host.clone_handle();
        let accept_task = tokio::spawn(async move {
            let (stream, peer_addr) = listener.accept().await.unwrap();
            host_handle.accept_screen(stream, peer_addr).await.unwrap();
        });

        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let _ = stream.set_nodelay(true);
        let mut cfg = viewer.session_config_inner(true);
        cfg.pin = None;
        cfg.screen_only = true;
        cfg.caps = Some(viewer_caps);
        let sess = dial_session(stream, addr, &cfg).await.unwrap();
        viewer.attach_screen_client(sess).await;
        accept_task.await.unwrap();

        (host, dir_h, viewer, dir_v)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn host_rejects_pre_consent_control_mutations_and_policy_overrides() {
        let (host, dir_h, viewer, dir_v) = setup_paired_screen_session(
            "policy-gate",
            vec!["screen".into()],
            vec!["screen".into(), tetherly_core::SCREEN_DISPLAYS_CAP.into()],
        )
        .await;

        host.screen_set_displays(vec![
            ScreenDisplayInfo::new(0, "Primary", 1920, 1080, 100, true, true),
            ScreenDisplayInfo::new(1, "Secondary", 1280, 720, 100, false, false),
        ]);
        host.screen_enable_watermark(true).await.unwrap();
        host.screen_whiteboard_set_policy(tetherly_core::WhiteboardPolicy {
            read_only: true,
            allow_peer_clear: false,
            max_items: 16,
        })
        .await
        .unwrap();

        // 1. Pre-consent mutations must all be ignored on the host.
        assert_eq!(host.screen_state(), ScreenState::Requested);
        viewer.screen_set_privacy_mode(true, true).await.unwrap();
        let _ = viewer
            .send_screen_control(ControlMsg::SetScreenRoi {
                x: 10,
                y: 20,
                w: 300,
                h: 200,
            })
            .await;
        let _ = viewer
            .send_screen_control(ControlMsg::SwitchDisplay { display_id: 1 })
            .await;
        let _ = viewer
            .send_screen_control(ControlMsg::SetWatermarkState {
                enabled: false,
                host_enforced: false,
            })
            .await;
        let _ = viewer
            .send_screen_control(ControlMsg::SetWhiteboardPolicy {
                read_only: false,
                allow_peer_clear: true,
                max_items: 100,
            })
            .await;
        let _ = viewer
            .send_screen_frame_raw(
                tetherly_core::ScreenAnnotationMsg::Policy(tetherly_core::WhiteboardPolicy {
                    read_only: false,
                    allow_peer_clear: true,
                    max_items: 100,
                })
                .to_frame()
                .unwrap(),
            )
            .await;
        let _ = viewer
            .send_screen_frame_raw(
                tetherly_core::ScreenAnnotationMsg::Add(tetherly_core::AnnotationItem {
                    id: 1,
                    author: "viewer".into(),
                    kind: tetherly_core::AnnotationKind::Stroke {
                        points: vec![(10, 10)],
                    },
                    color_rgb: [255, 0, 0],
                    thickness: 2,
                    alpha: 230,
                    ttl_ms: 0,
                    created_at_ms: 1,
                })
                .to_frame()
                .unwrap(),
            )
            .await;

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!host.screen_privacy_report().enabled);
        assert!(!host.shared.screen_roi.read().unwrap().active);
        assert_eq!(host.screen_active_display_id(), 0);
        assert!(host.screen_watermark_report().enabled);
        assert!(host.screen_watermark_report().host_enforced);
        assert!(host.screen_whiteboard_get_policy().read_only);
        assert!(host.shared.screen_annotations.read().unwrap().is_empty());

        // 2. Grant consent + start streaming: privacy toggle now works, while host_enforced
        // watermark and read-only whiteboard policy remain immutable to viewer overrides.
        host.screen_allow();
        viewer.screen_start().await.unwrap();
        assert_eq!(host.screen_state(), ScreenState::Streaming);

        viewer.screen_set_privacy_mode(true, true).await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !host.screen_privacy_report().enabled {
            if tokio::time::Instant::now() >= deadline {
                panic!("allowed viewer SetPrivacyMode must apply on host");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let _ = viewer
            .send_screen_control(ControlMsg::SetWatermarkState {
                enabled: false,
                host_enforced: false,
            })
            .await;
        let _ = viewer
            .send_screen_control(ControlMsg::SetWhiteboardPolicy {
                read_only: false,
                allow_peer_clear: true,
                max_items: 99,
            })
            .await;
        let _ = viewer
            .send_screen_frame_raw(
                tetherly_core::ScreenAnnotationMsg::Policy(tetherly_core::WhiteboardPolicy {
                    read_only: false,
                    allow_peer_clear: true,
                    max_items: 99,
                })
                .to_frame()
                .unwrap(),
            )
            .await;
        let _ = viewer
            .send_screen_frame_raw(
                tetherly_core::ScreenAnnotationMsg::Add(tetherly_core::AnnotationItem {
                    id: 2,
                    author: "viewer".into(),
                    kind: tetherly_core::AnnotationKind::Stroke {
                        points: vec![(20, 20)],
                    },
                    color_rgb: [255, 0, 0],
                    thickness: 2,
                    alpha: 230,
                    ttl_ms: 0,
                    created_at_ms: 2,
                })
                .to_frame()
                .unwrap(),
            )
            .await;

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let wm = host.screen_watermark_report();
        assert!(
            wm.enabled && wm.host_enforced,
            "viewer must not disable host_enforced watermark: {wm:?}"
        );
        let pol = host.screen_whiteboard_get_policy();
        assert!(
            pol.read_only && !pol.allow_peer_clear,
            "viewer must not weaken whiteboard policy: {pol:?}"
        );
        assert!(host.shared.screen_annotations.read().unwrap().is_empty());

        let _ = viewer.screen_stop_reported().await;
        host.shutdown();
        viewer.shutdown();
        let _ = std::fs::remove_dir_all(&dir_h);
        let _ = std::fs::remove_dir_all(&dir_v);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn screen_start_serializes_concurrent_calls_and_resets_ticket_on_cancel() {
        let (node, dir) = start_test_node("start-guard");
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        *node.shared.screen_ctl.lock().await = Some(tx);

        // 1. Cancelled screen_start future must reset the odd ticket window via Drop.
        {
            let fut = node.screen_start();
            tokio::pin!(fut);
            let _ = tokio::time::timeout(std::time::Duration::from_millis(30), &mut fut).await;
        }
        assert_eq!(
            node.shared
                .screen_start_ticket
                .load(std::sync::atomic::Ordering::SeqCst)
                % 2,
            0,
            "cancelled screen_start must restore even ticket parity"
        );
        assert!(!node
            .shared
            .screen_start_refused
            .load(std::sync::atomic::Ordering::SeqCst));

        // 2. Concurrent screen_start calls must serialize cleanly without panicking.
        let n1 = node.clone_handle();
        let n2 = node.clone_handle();
        let (r1, r2) = tokio::join!(n1.screen_start(), n2.screen_start());
        r1.unwrap();
        r2.unwrap();
        assert_eq!(
            node.shared
                .screen_start_ticket
                .load(std::sync::atomic::Ordering::SeqCst)
                % 2,
            0
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn screen_audio_capture_is_lazy_until_streaming_and_stops_on_mute_or_revoke() {
        let (host, dir_h, viewer, dir_v) = setup_paired_screen_session(
            "lazy-audio",
            vec!["screen".into(), tetherly_core::SCREEN_AUDIO_CAP.into()],
            vec!["screen".into(), tetherly_core::SCREEN_AUDIO_CAP.into()],
        )
        .await;

        let audio_st = host.shared.screen_audio();
        audio_st
            .force_capture_supported_for_test
            .store(true, std::sync::atomic::Ordering::Release);
        audio_st.wake.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        // Pre-consent: capture MUST stay inactive and zero starts.
        assert!(!audio_st
            .capture_active
            .load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(
            audio_st
                .capture_starts
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );

        // Grant consent + Start streaming -> capture starts lazily.
        host.screen_allow();
        viewer.screen_start().await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !audio_st
            .capture_active
            .load(std::sync::atomic::Ordering::Acquire)
        {
            if tokio::time::Instant::now() >= deadline {
                panic!("capture did not start once streaming");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            audio_st
                .capture_starts
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );

        // Mute -> capture stops off-thread.
        host.patch_remote_session_audio(tetherly_api::RemoteSessionAudioPatch {
            enabled: None,
            muted: Some(true),
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while audio_st
            .capture_active
            .load(std::sync::atomic::Ordering::Acquire)
        {
            if tokio::time::Instant::now() >= deadline {
                panic!("capture did not stop when muted");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            audio_st
                .capture_stops
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );

        // Unmute -> restarts lazily.
        host.patch_remote_session_audio(tetherly_api::RemoteSessionAudioPatch {
            enabled: None,
            muted: Some(false),
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !audio_st
            .capture_active
            .load(std::sync::atomic::Ordering::Acquire)
        {
            if tokio::time::Instant::now() >= deadline {
                panic!("capture did not restart when unmuted");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            audio_st
                .capture_starts
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );

        // Revoke -> stops capture.
        host.screen_revoke();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while audio_st
            .capture_active
            .load(std::sync::atomic::Ordering::Acquire)
        {
            if tokio::time::Instant::now() >= deadline {
                panic!("capture did not stop on screen_revoke");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            audio_st
                .capture_stops
                .load(std::sync::atomic::Ordering::Relaxed)
                >= 2
        );

        let _ = viewer.screen_stop_reported().await;
        host.shutdown();
        viewer.shutdown();
        let _ = std::fs::remove_dir_all(&dir_h);
        let _ = std::fs::remove_dir_all(&dir_v);
    }
}
