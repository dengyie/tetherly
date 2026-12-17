// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Screen audio sync, recording and playback.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tetherly_core::{
    ControlMsg, CoreError, ScreenFrame, ScreenPlaybackEngine, ScreenPlaybackReport,
    ScreenPlaybackState, ScreenRecordingMeta, ScreenRecordingReader, ScreenRecordingWriter,
    ScreenSnapshotReport, ScreenWatermarkReport, SCREEN_RECORDING_REPLAY_LIMIT_MAX,
};

const SCREEN_RECORDING_QUEUE_DEPTH: usize = 64;

enum RecordingWriterMsg {
    Frame { frame: ScreenFrame, now_us: u64 },
    Finish(std::sync::mpsc::Sender<Result<(), CoreError>>),
}

struct RecordingWriterStats {
    frames: AtomicU64,
    bytes: AtomicU64,
    dropped_frames: AtomicU64,
    last_seq: AtomicU64,
    dims: Mutex<(u16, u16)>,
    writer_failed: AtomicBool,
}

/// Active screen recording handle backed by a dedicated blocking writer thread
/// and bounded channel so slow disk I/O never stalls the async receive loop.
pub(super) struct ScreenRecordingSessionHandle {
    path: std::path::PathBuf,
    started_at_us: u64,
    stats: Arc<RecordingWriterStats>,
    tx: Option<std::sync::mpsc::SyncSender<RecordingWriterMsg>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl ScreenRecordingSessionHandle {
    pub(super) fn new(path: std::path::PathBuf, started_at_us: u64) -> Self {
        let (tx, rx) =
            std::sync::mpsc::sync_channel::<RecordingWriterMsg>(SCREEN_RECORDING_QUEUE_DEPTH);
        let stats = Arc::new(RecordingWriterStats {
            frames: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            last_seq: AtomicU64::new(0),
            dims: Mutex::new((0, 0)),
            writer_failed: AtomicBool::new(false),
        });
        let thread_path = path.clone();
        let thread_stats = Arc::clone(&stats);
        let join = std::thread::Builder::new()
            .name("tetherly-rec-writer".to_string())
            .spawn(move || {
                let mut writer: Option<ScreenRecordingWriter<std::io::BufWriter<std::fs::File>>> =
                    None;
                let mut first_err: Option<CoreError> = None;
                while let Ok(msg) = rx.recv() {
                    match msg {
                        RecordingWriterMsg::Frame { frame, now_us } => {
                            if first_err.is_some() {
                                continue;
                            }
                            if writer.is_none() {
                                let meta = ScreenRecordingMeta::from_frame(&frame, started_at_us);
                                match std::fs::File::create(&thread_path) {
                                    Ok(file) => {
                                        match ScreenRecordingWriter::new(
                                            meta,
                                            std::io::BufWriter::new(file),
                                        ) {
                                            Ok(w) => writer = Some(w),
                                            Err(e) => {
                                                tracing::warn!(%e, "screen recording header write failed");
                                                thread_stats
                                                    .writer_failed
                                                    .store(true, Ordering::Release);
                                                first_err = Some(e);
                                                continue;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        tracing::warn!(
                                            %e,
                                            path = %thread_path.display(),
                                            "screen recording file create failed"
                                        );
                                        thread_stats.writer_failed.store(true, Ordering::Release);
                                        first_err = Some(CoreError::OpenRefused(format!(
                                            "create recording: {e}"
                                        )));
                                        continue;
                                    }
                                }
                            }
                            if let Some(w) = writer.as_mut() {
                                if let Err(e) = w.append(&frame, now_us) {
                                    tracing::warn!(%e, "screen recording frame write failed");
                                    thread_stats.writer_failed.store(true, Ordering::Release);
                                    first_err = Some(e);
                                }
                            }
                        }
                        RecordingWriterMsg::Finish(ack_tx) => {
                            let finish_res = match (first_err.take(), writer.take()) {
                                (Some(e), Some(w)) => {
                                    let _ = w.finish();
                                    Err(e)
                                }
                                (Some(e), None) => Err(e),
                                (None, Some(w)) => w.finish().map(|_| ()),
                                (None, None) => Ok(()),
                            };
                            let _ = ack_tx.send(finish_res);
                            return;
                        }
                    }
                }
                if let Some(w) = writer.take() {
                    let _ = w.finish();
                }
            })
            .ok();
        Self {
            path,
            started_at_us,
            stats,
            tx: Some(tx),
            join,
        }
    }

    pub(super) fn try_enqueue(&self, frame: ScreenFrame, now_us: u64) {
        if self.stats.writer_failed.load(Ordering::Acquire) {
            return;
        }
        let Some(tx) = self.tx.as_ref() else {
            return;
        };
        {
            let mut dims = self.stats.dims.lock().expect("recording dims");
            if *dims == (0, 0) {
                *dims = (frame.rect.w, frame.rect.h);
            }
        }
        let seq = frame.seq;
        let est_bytes = frame.bytes.len() as u64 + 32;
        match tx.try_send(RecordingWriterMsg::Frame { frame, now_us }) {
            Ok(()) => {
                self.stats.frames.fetch_add(1, Ordering::Relaxed);
                self.stats.bytes.fetch_add(est_bytes, Ordering::Relaxed);
                self.stats.last_seq.store(seq, Ordering::Relaxed);
            }
            Err(std::sync::mpsc::TrySendError::Full(_)) => {
                let dropped = self.stats.dropped_frames.fetch_add(1, Ordering::Relaxed) + 1;
                if dropped == 1 || dropped % 60 == 0 {
                    tracing::warn!(
                        dropped_frames = dropped,
                        "screen recording writer queue full; dropping frame"
                    );
                }
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {}
        }
    }

    pub(super) fn finish(mut self) -> (std::path::PathBuf, u64, Result<(), CoreError>) {
        let frames = self.stats.frames.load(Ordering::Relaxed);
        let path = self.path.clone();
        let res = if let Some(tx) = self.tx.take() {
            let (ack_tx, ack_rx) = std::sync::mpsc::channel();
            if tx.send(RecordingWriterMsg::Finish(ack_tx)).is_ok() {
                ack_rx.recv().unwrap_or(Ok(()))
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        (path, frames, res)
    }
}

impl Drop for ScreenRecordingSessionHandle {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Node {
    /// Report the screen session recorder state and statistics (v2.15 / ADR-101).
    pub fn screen_recording_report(&self) -> ScreenRecordingReport {
        let peer = self
            .shared
            .screen_peer_recording
            .load(std::sync::atomic::Ordering::Relaxed);
        let guard = self.shared.screen_recording.lock().expect("recording");
        match guard.as_ref() {
            Some(s) => {
                let now_us = self.shared.clock.unix_us();
                let (width, height) = *s.stats.dims.lock().expect("recording dims");
                ScreenRecordingReport {
                    ok: true,
                    active: true,
                    path: s.path.display().to_string(),
                    frames_recorded: s.stats.frames.load(Ordering::Relaxed),
                    bytes_recorded: s.stats.bytes.load(Ordering::Relaxed),
                    started_at_us: s.started_at_us,
                    duration_us: now_us.saturating_sub(s.started_at_us),
                    last_frame_seq: s.stats.last_seq.load(Ordering::Relaxed),
                    peer_recording: peer,
                    width: u32::from(width),
                    height: u32::from(height),
                }
            }
            None => ScreenRecordingReport {
                ok: true,
                active: false,
                path: String::new(),
                frames_recorded: 0,
                bytes_recorded: 0,
                started_at_us: 0,
                duration_us: 0,
                last_frame_seq: 0,
                peer_recording: peer,
                width: 0,
                height: 0,
            },
        }
    }

    /// Start recording the locally presented screen stream into a TREC container
    /// (v2.15 / ADR-101). If a screen session is live, discloses the recording to
    /// the peer via ControlMsg::SetRecordingState.
    pub async fn screen_start_recording(
        &self,
        path: Option<String>,
    ) -> Result<ScreenRecordingReport, CoreError> {
        {
            let guard = self.shared.screen_recording.lock().expect("recording");
            if guard.is_some() {
                return Err(CoreError::InvalidConfig(
                    "screen recording already active; stop it first".into(),
                ));
            }
        }
        let resolved: std::path::PathBuf = match path.as_deref().map(str::trim) {
            Some(p) if !p.is_empty() => {
                let raw = std::path::PathBuf::from(p);
                if raw.file_name().is_none()
                    || raw
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(CoreError::UnsafeFileName);
                }
                if raw.is_absolute() {
                    raw
                } else {
                    self.shared.cfg.data_dir.join(raw)
                }
            }
            _ => {
                let ts = self.shared.clock.unix_us() / 1000;
                self.shared
                    .cfg
                    .data_dir
                    .join("recordings")
                    .join(format!("rec-{ts}.trec"))
            }
        };
        if let Some(parent) = resolved.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| CoreError::OpenRefused(format!("create recordings dir: {e}")))?;
        }
        let session = ScreenRecordingSessionHandle::new(resolved, self.shared.clock.unix_us());
        let conflict_session = {
            let mut guard = self.shared.screen_recording.lock().expect("recording");
            if guard.is_some() {
                Some(session)
            } else {
                *guard = Some(session);
                None
            }
        };
        if let Some(session) = conflict_session {
            let _ = tokio::task::spawn_blocking(move || session.finish()).await;
            return Err(CoreError::InvalidConfig(
                "screen recording already active; stop it first".into(),
            ));
        }

        let ctl_opt = self.shared.screen_ctl.lock().await.clone();
        if let Some(ctl) = ctl_opt {
            let _ = ctl
                .send(ControlMsg::SetRecordingState { active: true })
                .await;
        }
        Ok(self.screen_recording_report())
    }

    /// Stop the active screen session recording, flush the TREC container to disk
    /// and disclose the stop to a live peer (v2.15 / ADR-101).
    pub async fn screen_stop_recording(&self) -> Result<ScreenRecordingReport, CoreError> {
        let session = {
            let mut guard = self.shared.screen_recording.lock().expect("recording");
            guard.take()
        };
        if let Some(sess) = session {
            match tokio::task::spawn_blocking(move || sess.finish()).await {
                Ok((path, frames, res)) => {
                    if let Err(e) = res {
                        tracing::warn!(%e, "screen recording flush failed");
                    }
                    tracing::info!(
                        path = %path.display(),
                        frames,
                        "screen recording stopped"
                    );
                }
                Err(e) => {
                    tracing::warn!(%e, "screen recording finish worker panicked");
                }
            }
        }

        let ctl_opt = self.shared.screen_ctl.lock().await.clone();
        if let Some(ctl) = ctl_opt {
            let _ = ctl
                .send(ControlMsg::SetRecordingState { active: false })
                .await;
        }
        Ok(self.screen_recording_report())
    }

    /// Inspect a recorded TREC container: validate the header and return up to
    /// `limit` frame record summaries (v2.15 / ADR-101).
    pub fn screen_recording_replay(
        &self,
        path: String,
        limit: usize,
    ) -> Result<ScreenRecordingReplayReport, CoreError> {
        let resolved = self.validate_recording_replay_path(&path)?;
        read_recording_replay_blocking(&resolved, limit)
    }

    /// Async wrapper offloading TREC replay container decoding via `spawn_blocking`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn screen_recording_replay_async(
        &self,
        path: String,
        limit: usize,
    ) -> Result<ScreenRecordingReplayReport, CoreError> {
        let resolved = self.validate_recording_replay_path(&path)?;
        tokio::task::spawn_blocking(move || read_recording_replay_blocking(&resolved, limit))
            .await
            .map_err(|e| CoreError::OpenRefused(format!("recording replay task panicked: {e}")))?
    }

    fn validate_recording_replay_path(&self, path: &str) -> Result<std::path::PathBuf, CoreError> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidConfig(
                "recording path is required".into(),
            ));
        }
        let p = std::path::PathBuf::from(trimmed);
        self.resolve_recording_path(trimmed, &p)
    }

    /// Report current screen playback state and metrics (v2.16 / ADR-102).
    pub fn screen_playback_report(&self) -> ScreenPlaybackReport {
        let guard = self.shared.screen_playback.lock().expect("playback");
        match guard.as_ref() {
            Some(s) => s.current_report(),
            None => ScreenPlaybackReport::default(),
        }
    }

    /// Start in-container screen session playback from a recorded TREC container (v2.16 / ADR-102).
    pub async fn screen_playback_start(
        &self,
        path: String,
        speed: Option<f32>,
        loop_enabled: Option<bool>,
    ) -> Result<ScreenPlaybackReport, CoreError> {
        {
            let guard = self.shared.screen_playback.lock().expect("playback");
            if let Some(s) = guard.as_ref() {
                let state = s.state();
                if state == ScreenPlaybackState::Playing || state == ScreenPlaybackState::Paused {
                    return Err(CoreError::InvalidConfig(
                        "screen playback already active; stop it first".into(),
                    ));
                }
            }
        }

        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidConfig(
                "playback recording path is required".into(),
            ));
        }
        let raw = std::path::PathBuf::from(trimmed);
        if raw.file_name().is_none()
            || raw
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(CoreError::UnsafeFileName);
        }
        let resolved = if raw.is_absolute() {
            raw
        } else {
            self.shared.cfg.data_dir.join(raw)
        };

        let sp = speed.unwrap_or(1.0).max(0.0);
        let lp = loop_enabled.unwrap_or(false);

        let resolved_bg = resolved.clone();
        let mut engine = tokio::task::spawn_blocking(move || {
            if !resolved_bg.exists() {
                return Err(CoreError::OpenRefused(format!(
                    "recording file not found: {}",
                    resolved_bg.display()
                )));
            }
            ScreenPlaybackEngine::from_file(&resolved_bg, sp, lp)
        })
        .await
        .map_err(|e| CoreError::OpenRefused(format!("playback open worker panicked: {e}")))??;
        let mut rep = engine.report();
        rep.path = resolved.display().to_string();

        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        let paused = Arc::new(AtomicBool::new(false));
        let speed_atomic = Arc::new(AtomicU32::new(sp.to_bits()));
        let loop_atomic = Arc::new(AtomicBool::new(lp));
        let report_arc = Arc::new(Mutex::new(rep.clone()));

        let session = ScreenPlaybackSession {
            path: resolved.clone(),
            stop_tx,
            paused: paused.clone(),
            speed: speed_atomic.clone(),
            loop_enabled: loop_atomic.clone(),
            report: report_arc.clone(),
        };
        *self.shared.screen_playback.lock().expect("playback") = Some(session);

        let shared = self.shared.clone();
        let rep_clone = report_arc.clone();
        let path_str = resolved.display().to_string();

        tokio::task::spawn_blocking(move || {
            while !*stop_rx.borrow() {
                if stop_rx.has_changed().unwrap_or(false) && *stop_rx.borrow_and_update() {
                    break;
                }
                if paused.load(std::sync::atomic::Ordering::Relaxed) {
                    engine.pause();
                    let mut r = engine.report();
                    r.path = path_str.clone();
                    *rep_clone.lock().expect("lock") = r;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                } else if engine.state() == ScreenPlaybackState::Paused {
                    engine.resume();
                }

                let curr_sp =
                    f32::from_bits(speed_atomic.load(std::sync::atomic::Ordering::Relaxed));
                if (curr_sp - engine.speed()).abs() > f32::EPSILON {
                    engine.set_speed(curr_sp);
                }
                let curr_lp = loop_atomic.load(std::sync::atomic::Ordering::Relaxed);
                if curr_lp != engine.loop_enabled() {
                    engine.set_loop_enabled(curr_lp);
                }

                let res = engine.step(&*shared.screen_sink);
                let mut r = engine.report();
                r.path = path_str.clone();

                match res {
                    Ok(Some(mut frame)) => {
                        {
                            let wm_cfg = shared.screen_watermark.read().expect("lock");
                            if wm_cfg.enabled {
                                let peer_id_str = shared
                                    .screen_peer
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.clone())
                                    .map(|p| p.to_string())
                                    .unwrap_or_else(|| "playback".to_string());
                                let time_str = format!("{}", shared.clock.unix_us() / 1_000_000);
                                if let Ok(applied) =
                                    frame.apply_watermark(&wm_cfg, &peer_id_str, &time_str)
                                {
                                    if applied {
                                        shared
                                            .screen_watermark_frames
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                        {
                            let now_ms = shared.clock.unix_us() / 1_000;
                            let annotations = shared.screen_annotations.read().expect("lock");
                            if !annotations.is_empty() {
                                let _ = frame.apply_annotations(&annotations, now_ms);
                            }
                            if let Some(laser) =
                                shared.screen_laser_pointer.read().expect("lock").as_ref()
                            {
                                let _ = frame.apply_laser_pointer(laser);
                            }
                        }
                        let _ = shared.screen_observer.lock().map(|o| o.present(&frame));
                        *shared.screen_last_frame.lock().expect("last_frame") = Some(frame.clone());
                        if !*stop_rx.borrow() {
                            *rep_clone.lock().expect("lock") = r;
                        }
                    }
                    Ok(None) => {
                        if !*stop_rx.borrow() {
                            *rep_clone.lock().expect("lock") = r;
                        }
                        if engine.state() == ScreenPlaybackState::Finished
                            || engine.state() == ScreenPlaybackState::Stopped
                        {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(e) => {
                        tracing::warn!(%e, "screen playback step error");
                        r.state = ScreenPlaybackState::Stopped.as_str().to_string();
                        *rep_clone.lock().expect("lock") = r;
                        break;
                    }
                }
            }
            if *stop_rx.borrow() {
                let mut guard = rep_clone.lock().expect("lock");
                guard.state = ScreenPlaybackState::Stopped.as_str().to_string();
            }
        });

        Ok(rep)
    }

    /// Pause the active screen playback session (v2.16 / ADR-102).
    pub fn screen_playback_pause(&self) -> Result<ScreenPlaybackReport, CoreError> {
        let guard = self.shared.screen_playback.lock().expect("playback");
        if let Some(s) = guard.as_ref() {
            if s.state() == ScreenPlaybackState::Finished
                || s.state() == ScreenPlaybackState::Stopped
            {
                return Err(CoreError::InvalidConfig("playback is not active".into()));
            }
            s.paused.store(true, std::sync::atomic::Ordering::Relaxed);
            let mut r = s.report.lock().expect("lock");
            r.state = ScreenPlaybackState::Paused.as_str().to_string();
            Ok(r.clone())
        } else {
            Err(CoreError::InvalidConfig(
                "no screen playback session active".into(),
            ))
        }
    }

    /// Resume the paused screen playback session (v2.16 / ADR-102).
    pub fn screen_playback_resume(&self) -> Result<ScreenPlaybackReport, CoreError> {
        let guard = self.shared.screen_playback.lock().expect("playback");
        if let Some(s) = guard.as_ref() {
            if s.state() == ScreenPlaybackState::Finished
                || s.state() == ScreenPlaybackState::Stopped
            {
                return Err(CoreError::InvalidConfig("playback is not active".into()));
            }
            s.paused.store(false, std::sync::atomic::Ordering::Relaxed);
            let mut r = s.report.lock().expect("lock");
            r.state = ScreenPlaybackState::Playing.as_str().to_string();
            Ok(r.clone())
        } else {
            Err(CoreError::InvalidConfig(
                "no screen playback session active".into(),
            ))
        }
    }

    /// Stop the active screen playback session (v2.16 / ADR-102).
    pub fn screen_playback_stop(&self) -> Result<ScreenPlaybackReport, CoreError> {
        let report = {
            let guard = self.shared.screen_playback.lock().expect("playback");
            if let Some(s) = guard.as_ref() {
                let _ = s.stop_tx.send(true);
                let mut r = s.report.lock().expect("lock");
                r.state = ScreenPlaybackState::Stopped.as_str().to_string();
                Ok(r.clone())
            } else {
                Ok(ScreenPlaybackReport::default())
            }
        };
        self.reset_screen_frame_buffers();
        report
    }

    /// Capture a live screen snapshot as raw or standard BMP/PNG bytes along with a structured telemetry report (v2.17 / ADR-103).
    ///
    /// When privacy mode is enabled (`screen_privacy_enabled`), screen contents are strictly blanked (all zero pixels)
    /// to prevent surveillance while returning `privacy_blanked: true`.
    pub fn screen_snapshot_data(
        &self,
        format: Option<String>,
    ) -> Result<(Vec<u8>, ScreenSnapshotReport), CoreError> {
        self.screen_snapshot_data_with_options(format, true)
    }

    fn snapshot_remote_viewer_active(&self) -> bool {
        self.remote_session_active()
            || self
                .shared
                .screen_ctl
                .try_lock()
                .map(|g| g.is_some())
                .unwrap_or(false)
    }

    fn resolve_recording_path(
        &self,
        trimmed: &str,
        raw_path: &std::path::Path,
    ) -> Result<std::path::PathBuf, CoreError> {
        if raw_path.file_name().is_none()
            || raw_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(CoreError::UnsafeFileName);
        }
        if raw_path.is_absolute() {
            return Ok(raw_path.to_path_buf());
        }
        if trimmed.starts_with('/')
            || trimmed.starts_with('\\')
            || raw_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::RootDir | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(CoreError::UnsafeFileName);
        }
        let candidate = self.shared.cfg.data_dir.join(raw_path);
        if let Ok(base_canon) = std::fs::canonicalize(&self.shared.cfg.data_dir) {
            if std::fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_symlink()) {
                let canon =
                    std::fs::canonicalize(&candidate).map_err(|_| CoreError::UnsafeFileName)?;
                if !canon.starts_with(&base_canon) {
                    return Err(CoreError::UnsafeFileName);
                }
                return Ok(canon);
            }
            if let Ok(canon) = std::fs::canonicalize(&candidate) {
                if !canon.starts_with(&base_canon) {
                    return Err(CoreError::UnsafeFileName);
                }
                return Ok(canon);
            }
            let mut anc = candidate.parent();
            while let Some(dir) = anc {
                if dir.exists() {
                    let canon_dir =
                        std::fs::canonicalize(dir).map_err(|_| CoreError::UnsafeFileName)?;
                    if !canon_dir.starts_with(&base_canon) {
                        return Err(CoreError::UnsafeFileName);
                    }
                    break;
                }
                anc = dir.parent();
            }
        }
        Ok(candidate)
    }

    /// Capture a live screen snapshot with control over whether `data_base64` is populated.
    pub fn screen_snapshot_data_with_options(
        &self,
        format: Option<String>,
        include_base64: bool,
    ) -> Result<(Vec<u8>, ScreenSnapshotReport), CoreError> {
        let fmt = format
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| "bmp".to_string());
        if fmt != "bmp" && fmt != "png" && fmt != "raw" && fmt != "json" {
            return Err(CoreError::InvalidConfig(format!(
                "unsupported snapshot format: {fmt} (supported: bmp, png, raw, json)"
            )));
        }

        // 1. Fetch latest live frame: cached last frame -> observer sink -> screen source grab
        let cached = self
            .shared
            .screen_last_frame
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| {
                self.shared
                    .screen_observer
                    .lock()
                    .ok()
                    .and_then(|o| o.last())
            });
        let mut frame = match cached {
            Some(f) => f,
            None if self.snapshot_remote_viewer_active() => {
                return Err(CoreError::ScreenRefused(
                    "remote desktop snapshot unavailable under H.264 pass-through; retry or capture canvas".into(),
                ));
            }
            None => self
                .shared
                .screen_source
                .grab()
                .ok()
                .flatten()
                .ok_or_else(|| {
                    CoreError::ScreenRefused("no screen frame available for snapshot".into())
                })?,
        };

        // 2. If frame is compressed, decode it to raw pixel buffer using negotiated codec
        if frame.compressed() {
            let codec = if frame.codec_tag == tetherly_core::SCREEN_COMPRESS_H264 {
                self.shared.screen_codec_h264.clone()
            } else {
                self.shared.screen_codec.clone()
            };
            let raw = codec.decompress_frame(
                &frame.bytes,
                frame.rect.w,
                frame.rect.h,
                frame.raw_len(),
            )?;
            frame = ScreenFrame {
                bytes: raw,
                codec_tag: tetherly_core::SCREEN_COMPRESS_NONE,
                ..frame
            };
        }

        // 3. Privacy defense check (ADR-098): blank screen if privacy mode is active
        let privacy_active = self
            .shared
            .screen_privacy_enabled
            .load(std::sync::atomic::Ordering::Relaxed);
        if privacy_active {
            frame.bytes.fill(0);
        }

        // 4. Dynamic security watermark overlay (ADR-104)
        let mut watermarked = false;
        if !privacy_active {
            let wm_cfg = self.shared.screen_watermark.read().expect("lock");
            if wm_cfg.enabled {
                let peer_id_str = self
                    .shared
                    .screen_peer
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "local".to_string());
                let time_str = format!("{}", self.shared.clock.unix_us() / 1_000_000);
                if let Ok(applied) = frame.apply_watermark(&wm_cfg, &peer_id_str, &time_str) {
                    watermarked = applied;
                    if applied {
                        self.shared
                            .screen_watermark_frames
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            // Collaborative whiteboard annotations & transient virtual laser pointer (ADR-105)
            let now_ms = self.shared.clock.unix_us() / 1_000;
            let annotations = self.shared.screen_annotations.read().expect("lock");
            if !annotations.is_empty() {
                let _ = frame.apply_annotations(&annotations, now_ms);
            }
            if let Some(laser) = self
                .shared
                .screen_laser_pointer
                .read()
                .expect("lock")
                .as_ref()
            {
                let _ = frame.apply_laser_pointer(laser);
            }
        }

        // 5. Encode image bytes
        let (bytes, final_fmt) = if fmt == "raw" {
            (frame.bytes.clone(), "raw".to_string())
        } else if fmt == "png" {
            let png_bytes = encode_frame_png_rgba(&frame, privacy_active)?;
            (png_bytes, "png".to_string())
        } else {
            let bmp = frame.to_bmp()?;
            (bmp, "bmp".to_string())
        };

        let saved_path = None;

        self.shared
            .screen_snapshot_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let data_b64 = if include_base64 && saved_path.is_none() {
            use base64::engine::general_purpose::STANDARD;
            use base64::Engine;
            Some(STANDARD.encode(&bytes))
        } else {
            None
        };

        let report = ScreenSnapshotReport {
            ok: true,
            source: if self.screen_playback_report().state == "playing" {
                "playback".to_string()
            } else {
                "live".to_string()
            },
            frame_seq: frame.seq,
            pts_us: self.shared.clock.unix_us(),
            width: frame.rect.w as u32,
            height: frame.rect.h as u32,
            format: final_fmt,
            bytes_len: bytes.len(),
            privacy_blanked: privacy_active,
            watermarked,
            path: saved_path,
            data_base64: data_b64,
        };

        Ok((bytes, report))
    }

    /// Capture a live screen snapshot and return its structured telemetry report (v2.17 / ADR-103).
    pub fn screen_snapshot(
        &self,
        format: Option<String>,
    ) -> Result<ScreenSnapshotReport, CoreError> {
        self.screen_snapshot_data(format).map(|(_, rep)| rep)
    }

    /// Extract a single frame from a recording container (.trec) and export as BMP (v2.17 / ADR-103).
    pub fn screen_recording_snapshot_data(
        &self,
        path: &str,
        frame_seq: Option<u64>,
        pts_us: Option<u64>,
    ) -> Result<(Vec<u8>, ScreenSnapshotReport), CoreError> {
        self.screen_recording_snapshot_data_with_options(path, frame_seq, pts_us, true)
    }

    /// Extract a single frame from a recording container (.trec) with optional Base64 encoding.
    pub fn screen_recording_snapshot_data_with_options(
        &self,
        path: &str,
        frame_seq: Option<u64>,
        pts_us: Option<u64>,
        include_base64: bool,
    ) -> Result<(Vec<u8>, ScreenSnapshotReport), CoreError> {
        let trimmed_path = path.trim();
        if trimmed_path.is_empty() {
            return Err(CoreError::InvalidConfig(
                "recording path cannot be empty".into(),
            ));
        }
        let raw_path = std::path::PathBuf::from(trimmed_path);
        let resolved = self.resolve_recording_path(trimmed_path, &raw_path)?;

        let file = std::fs::File::open(&resolved).map_err(|e| {
            CoreError::InvalidConfig(format!("failed to open recording file {trimmed_path}: {e}"))
        })?;
        let mut reader = ScreenRecordingReader::new(std::io::BufReader::new(file))?;
        let (frame, frame_pts) = reader
            .extract_frame_with_pts(frame_seq, pts_us)?
            .ok_or_else(|| {
                CoreError::ScreenRefused("no matching frame found in recording".into())
            })?;

        let bmp_bytes = frame.to_bmp()?;

        let saved_path = None;

        self.shared
            .screen_snapshot_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let data_b64 = if include_base64 && saved_path.is_none() {
            use base64::engine::general_purpose::STANDARD;
            use base64::Engine;
            Some(STANDARD.encode(&bmp_bytes))
        } else {
            None
        };

        let report = ScreenSnapshotReport {
            ok: true,
            source: "recording".to_string(),
            frame_seq: frame.seq,
            pts_us: frame_pts,
            width: frame.rect.w as u32,
            height: frame.rect.h as u32,
            format: "bmp".to_string(),
            bytes_len: bmp_bytes.len(),
            privacy_blanked: false,
            watermarked: false,
            path: saved_path,
            data_base64: data_b64,
        };

        Ok((bmp_bytes, report))
    }

    /// Extract a single frame from a recording container (.trec) and return report (v2.17 / ADR-103).
    pub fn screen_recording_snapshot(
        &self,
        path: &str,
        frame_seq: Option<u64>,
        pts_us: Option<u64>,
    ) -> Result<ScreenSnapshotReport, CoreError> {
        self.screen_recording_snapshot_data(path, frame_seq, pts_us)
            .map(|(_, rep)| rep)
    }

    /// Report dynamic security watermark status and configuration (v2.18 / ADR-104).
    pub fn screen_watermark_report(&self) -> ScreenWatermarkReport {
        let cfg = self.shared.screen_watermark.read().expect("lock").clone();
        let peer_id = self
            .shared
            .screen_peer
            .lock()
            .ok()
            .and_then(|p| p.clone())
            .map(|p| p.to_string())
            .unwrap_or_else(|| "local".to_string());
        let timestamp = format!("{}", self.shared.clock.unix_us() / 1_000_000);
        let frames = self.shared.screen_watermark_frames.load(Ordering::Relaxed);
        let mut rep = cfg.report(&peer_id, &timestamp, frames);
        if self
            .shared
            .screen_peer_watermark_enforced
            .load(Ordering::Relaxed)
        {
            rep.host_enforced = true;
        }
        rep
    }

    /// Set dynamic security watermark configuration with host enforcement check (v2.18 / ADR-104).
    pub async fn screen_set_watermark(
        &self,
        update: ScreenWatermarkUpdate,
    ) -> Result<ScreenWatermarkReport, CoreError> {
        // If peer host enforced watermark, visitor cannot disable it
        if let Some(false) = update.enabled {
            if self
                .shared
                .screen_peer_watermark_enforced
                .load(Ordering::Relaxed)
            {
                return Err(CoreError::InvalidConfig(
                    "watermark is enforced by host and cannot be disabled".into(),
                ));
            }
        }

        let (enabled, host_enforced) = {
            let mut cfg = self.shared.screen_watermark.write().expect("lock");
            if let Some(e) = update.enabled {
                cfg.enabled = e;
            }
            if let Some(he) = update.host_enforced {
                cfg.host_enforced = he;
            }
            if let Some(t) = update.text_template {
                let trimmed = t.trim();
                if trimmed.is_empty() {
                    return Err(CoreError::InvalidConfig(
                        "watermark text cannot be empty".into(),
                    ));
                }
                cfg.text_template = trimmed.to_string();
            }
            if let Some(op) = update.opacity {
                cfg.opacity = op;
            }
            if let Some(c) = update.color_rgb {
                cfg.color_rgb = c;
            }
            if let Some(s) = update.scale {
                if s == 0 || s > 4 {
                    return Err(CoreError::InvalidConfig(
                        "watermark scale must be between 1 and 4".into(),
                    ));
                }
                cfg.scale = s;
            }
            if let Some(p) = update.pattern {
                cfg.pattern = p.parse()?;
            }
            if let Some(sx) = update.spacing_x {
                cfg.spacing_x = sx.max(40);
            }
            if let Some(sy) = update.spacing_y {
                cfg.spacing_y = sy.max(30);
            }
            (cfg.enabled, cfg.host_enforced)
        };

        // Synchronize to peer via screen control channel
        let msg = ControlMsg::SetWatermarkState {
            enabled,
            host_enforced,
        };
        let _ = self.send_screen_control(msg).await;

        Ok(self.screen_watermark_report())
    }

    /// Enable dynamic security watermark with optional host enforcement (v2.18 / ADR-104).
    pub async fn screen_enable_watermark(
        &self,
        host_enforced: bool,
    ) -> Result<ScreenWatermarkReport, CoreError> {
        self.screen_set_watermark(ScreenWatermarkUpdate {
            enabled: Some(true),
            host_enforced: Some(host_enforced),
            ..Default::default()
        })
        .await
    }

    /// Disable dynamic security watermark, blocked if host enforced (v2.18 / ADR-104).
    pub async fn screen_disable_watermark(&self) -> Result<ScreenWatermarkReport, CoreError> {
        self.screen_set_watermark(ScreenWatermarkUpdate {
            enabled: Some(false),
            host_enforced: Some(false),
            ..Default::default()
        })
        .await
    }

    /// Add a collaborative screen annotation item (v2.19 / ADR-105, v2.20 / ADR-106).
    pub async fn screen_add_annotation(
        &self,
        mut item: tetherly_core::AnnotationItem,
    ) -> Result<u32, CoreError> {
        if item.created_at_ms == 0 {
            item.created_at_ms = self.shared.clock.unix_ms();
        }
        let item_id = {
            let mut wb = self.shared.screen_whiteboard.write().expect("lock");
            let id = wb.add_item(item.clone())?;
            item.id = id;
            *self.shared.screen_annotations.write().expect("lock") = wb.active_items().to_vec();
            id
        };
        self.shared
            .screen_annotation_count
            .fetch_add(1, Ordering::Relaxed);

        // Broadcast/synchronize to peer via dedicated annotation frame
        let msg = tetherly_core::ScreenAnnotationMsg::Add(item.clone());
        if let Ok(frame) = msg.to_frame() {
            let _ = self.send_screen_frame_raw(frame).await;
        }

        Ok(item_id)
    }

    /// Clear all collaborative screen whiteboard annotations (v2.19 / ADR-105, v2.20 / ADR-106).
    pub async fn screen_clear_annotations(&self) -> Result<(), CoreError> {
        {
            let mut wb = self.shared.screen_whiteboard.write().expect("lock");
            wb.clear();
            self.shared
                .screen_annotations
                .write()
                .expect("lock")
                .clear();
        }

        // Broadcast clear control to peer
        let _ = self.send_screen_control(ControlMsg::ClearAnnotations).await;
        // Also send dedicated clear frame
        let msg = tetherly_core::ScreenAnnotationMsg::Clear;
        if let Ok(frame) = msg.to_frame() {
            let _ = self.send_screen_frame_raw(frame).await;
        }
        Ok(())
    }

    /// Undo last annotation for a specific author or global (v2.20 / ADR-106).
    pub async fn screen_whiteboard_undo(
        &self,
        author: Option<&str>,
    ) -> Result<Option<tetherly_core::AnnotationItem>, CoreError> {
        let undone = {
            let mut wb = self.shared.screen_whiteboard.write().expect("lock");
            let res = wb.undo(author);
            *self.shared.screen_annotations.write().expect("lock") = wb.active_items().to_vec();
            res
        };
        if undone.is_some() {
            self.shared
                .screen_whiteboard_undo_count
                .fetch_add(1, Ordering::Relaxed);
            let author_str = author.unwrap_or("").to_string();
            let author_hash = tetherly_core::hash_author(&author_str);
            let _ = self
                .send_screen_control(ControlMsg::WhiteboardUndo { author_hash })
                .await;
            let msg = tetherly_core::ScreenAnnotationMsg::Undo { author: author_str };
            if let Ok(frame) = msg.to_frame() {
                let _ = self.send_screen_frame_raw(frame).await;
            }
        }
        Ok(undone)
    }

    /// Redo last undone annotation for a specific author or global (v2.20 / ADR-106).
    pub async fn screen_whiteboard_redo(
        &self,
        author: Option<&str>,
    ) -> Result<Option<tetherly_core::AnnotationItem>, CoreError> {
        let redone = {
            let mut wb = self.shared.screen_whiteboard.write().expect("lock");
            let res = wb.redo(author);
            *self.shared.screen_annotations.write().expect("lock") = wb.active_items().to_vec();
            res
        };
        if let Some(ref it) = redone {
            self.shared
                .screen_whiteboard_redo_count
                .fetch_add(1, Ordering::Relaxed);
            let author_str = author.unwrap_or("").to_string();
            let author_hash = tetherly_core::hash_author(&author_str);
            let _ = self
                .send_screen_control(ControlMsg::WhiteboardRedo { author_hash })
                .await;
            let msg = tetherly_core::ScreenAnnotationMsg::Redo { author: author_str };
            if let Ok(frame) = msg.to_frame() {
                let _ = self.send_screen_frame_raw(frame).await;
            }
            let add_msg = tetherly_core::ScreenAnnotationMsg::Add(it.clone());
            if let Ok(frame) = add_msg.to_frame() {
                let _ = self.send_screen_frame_raw(frame).await;
            }
        }
        Ok(redone)
    }

    /// Export whiteboard vector snapshot (v2.20 / ADR-106).
    pub fn screen_whiteboard_export(&self) -> Result<tetherly_core::WhiteboardSnapshot, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        let session_id = self.shared.identity.device_id().to_string();
        let snapshot = {
            let wb = self.shared.screen_whiteboard.read().expect("lock");
            wb.export_snapshot(session_id, now_ms)
        };
        Ok(snapshot)
    }

    /// Import whiteboard vector snapshot (v2.20 / ADR-106).
    pub async fn screen_whiteboard_import(
        &self,
        snapshot: tetherly_core::WhiteboardSnapshot,
        replace: bool,
    ) -> Result<usize, CoreError> {
        let count = {
            let mut wb = self.shared.screen_whiteboard.write().expect("lock");
            let c = wb.import_snapshot(snapshot.clone(), replace)?;
            *self.shared.screen_annotations.write().expect("lock") = wb.active_items().to_vec();
            c
        };
        let msg = tetherly_core::ScreenAnnotationMsg::Snapshot(snapshot);
        if let Ok(frame) = msg.to_frame() {
            let _ = self.send_screen_frame_raw(frame).await;
        }
        Ok(count)
    }

    /// Update whiteboard policy (v2.20 / ADR-106).
    pub async fn screen_whiteboard_set_policy(
        &self,
        policy: tetherly_core::WhiteboardPolicy,
    ) -> Result<(), CoreError> {
        {
            let mut wb = self.shared.screen_whiteboard.write().expect("lock");
            wb.set_policy(policy);
        }
        let msg = ControlMsg::SetWhiteboardPolicy {
            read_only: policy.read_only,
            allow_peer_clear: policy.allow_peer_clear,
            max_items: policy.max_items,
        };
        let _ = self.send_screen_control(msg).await;
        let frame_msg = tetherly_core::ScreenAnnotationMsg::Policy(policy);
        if let Ok(frame) = frame_msg.to_frame() {
            let _ = self.send_screen_frame_raw(frame).await;
        }
        Ok(())
    }

    /// Get current whiteboard policy (v2.20 / ADR-106).
    pub fn screen_whiteboard_get_policy(&self) -> tetherly_core::WhiteboardPolicy {
        self.shared.screen_whiteboard.read().expect("lock").policy()
    }

    /// Update transient virtual laser pointer state (v2.19 / ADR-105).
    pub async fn screen_set_laser_pointer(
        &self,
        state: tetherly_core::LaserPointerState,
    ) -> Result<(), CoreError> {
        let active = state.active;
        let x = state.x;
        let y = state.y;
        let color_rgb = state.color_rgb;

        *self.shared.screen_laser_pointer.write().expect("lock") =
            if active { Some(state) } else { None };
        self.shared
            .screen_laser_updates
            .fetch_add(1, Ordering::Relaxed);

        // Send 14-byte ControlMsg Tag 11
        let msg = ControlMsg::SetLaserPointer {
            x,
            y,
            active,
            color_rgb,
        };
        let _ = self.send_screen_control(msg).await;
        Ok(())
    }

    /// Report current collaborative annotations and laser pointer state (v2.19 / ADR-105, v2.20 / ADR-106).
    pub fn screen_annotation_report(&self) -> tetherly_core::ScreenAnnotationReport {
        let now_ms = self.shared.clock.unix_ms();
        let (items, policy, redo_cnt) = {
            let mut wb = self.shared.screen_whiteboard.write().expect("lock");
            wb.prune_expired(now_ms);
            *self.shared.screen_annotations.write().expect("lock") = wb.active_items().to_vec();
            (wb.active_items().to_vec(), wb.policy(), wb.redo_count())
        };
        let laser = *self.shared.screen_laser_pointer.read().expect("lock");
        tetherly_core::ScreenAnnotationReport {
            ok: true,
            annotations_count: items.len(),
            laser_active: laser.as_ref().map(|l| l.active).unwrap_or(false),
            laser,
            annotations: items,
            total_annotations_added: self.shared.screen_annotation_count.load(Ordering::Relaxed),
            laser_updates_total: self.shared.screen_laser_updates.load(Ordering::Relaxed),
            timestamp_ms: now_ms,
            whiteboard_policy: policy,
            redo_count: redo_cnt,
        }
    }
}

fn encode_frame_png_rgba(frame: &ScreenFrame, force_opaque: bool) -> Result<Vec<u8>, CoreError> {
    if frame.compressed() {
        return Err(CoreError::ScreenRefused(
            "cannot encode compressed frame directly to png; decode first".into(),
        ));
    }
    let w = frame.rect.w as u32;
    let h = frame.rect.h as u32;
    if w == 0 || h == 0 {
        return Err(CoreError::ScreenRefused("frame has zero dimensions".into()));
    }
    let pixel_bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|v| v.checked_mul(4))
        .ok_or(CoreError::ScreenTooLarge)?;
    if frame.bytes.len() < pixel_bytes {
        return Err(CoreError::ScreenFrame);
    }

    let rgba_owned: Vec<u8>;
    let rgba: &[u8] = match frame.format {
        tetherly_core::PixelFormat::Rgba8 if !force_opaque => &frame.bytes[..pixel_bytes],
        tetherly_core::PixelFormat::Rgba8 => {
            let mut buf = frame.bytes[..pixel_bytes].to_vec();
            for px in buf.chunks_exact_mut(4) {
                px[3] = 255;
            }
            rgba_owned = buf;
            &rgba_owned
        }
        tetherly_core::PixelFormat::Bgra8 => {
            let mut buf = Vec::with_capacity(pixel_bytes);
            for px in frame.bytes[..pixel_bytes].chunks_exact(4) {
                buf.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            rgba_owned = buf;
            &rgba_owned
        }
    };

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| CoreError::InvalidConfig(format!("png header: {e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| CoreError::InvalidConfig(format!("png encode: {e}")))?;
    }
    Ok(out)
}

fn read_recording_replay_blocking(
    resolved: &std::path::Path,
    limit: usize,
) -> Result<ScreenRecordingReplayReport, CoreError> {
    let file = std::fs::File::open(resolved)
        .map_err(|e| CoreError::OpenRefused(format!("open recording: {e}")))?;
    let mut reader = ScreenRecordingReader::new(std::io::BufReader::new(file))?;
    let eff_limit = limit.clamp(1, SCREEN_RECORDING_REPLAY_LIMIT_MAX);
    let mut records = Vec::new();
    let mut truncated = false;
    while let Some(r) = reader.next_record()? {
        if records.len() < eff_limit {
            records.push(ScreenRecordingReplayRecord {
                seq: r.seq,
                pts_us: r.pts_us,
                len: r.payload.len(),
            });
        } else {
            truncated = true;
            break;
        }
    }
    let meta = reader.meta().clone();
    Ok(ScreenRecordingReplayReport {
        ok: true,
        path: resolved.display().to_string(),
        width: meta.width,
        height: meta.height,
        format_tag: meta.format_tag,
        codec_tag: meta.codec_tag,
        started_at_us: meta.started_at_us,
        records_returned: records.len(),
        records,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct CountingScreenSource {
        grabs: Arc<AtomicUsize>,
    }

    impl tetherly_core::ScreenSource for CountingScreenSource {
        fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
            self.grabs.fetch_add(1, Ordering::SeqCst);
            let rect = tetherly_core::ScreenRect::new(0, 0, 2, 2)?;
            Ok(Some(ScreenFrame::raw(
                1,
                rect,
                tetherly_core::PixelFormat::Rgba8,
                vec![255; 16],
            )?))
        }
    }

    fn test_node(
        tag: &str,
        source: Option<Arc<dyn tetherly_core::ScreenSource>>,
    ) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-screen-media-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let node = Node::start(NodeConfig {
            data_dir: dir.clone(),
            loopback_only: true,
            ui_port: 0,
            screen_source: source,
            ..NodeConfig::default()
        })
        .unwrap();
        (node, dir)
    }

    #[tokio::test]
    async fn snapshot_never_falls_back_to_local_source_under_remote_viewer_session() {
        let grabs = Arc::new(AtomicUsize::new(0));
        let (node, dir) = test_node(
            "remote_no_grab",
            Some(Arc::new(CountingScreenSource {
                grabs: grabs.clone(),
            })),
        );
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        *node.shared.screen_ctl.lock().await = Some(tx);

        let err = node
            .screen_snapshot_data_with_options(Some("bmp".to_string()), false)
            .unwrap_err();
        assert!(
            matches!(err, CoreError::ScreenRefused(ref m) if m.contains("H.264 pass-through")),
            "unexpected err: {err:?}"
        );
        assert_eq!(grabs.load(Ordering::SeqCst), 0);

        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_can_skip_base64_and_encode_fast_png() {
        let grabs = Arc::new(AtomicUsize::new(0));
        let (node, dir) = test_node(
            "skip_b64_png",
            Some(Arc::new(CountingScreenSource { grabs })),
        );

        let (bmp_bytes, bmp_rep) = node
            .screen_snapshot_data_with_options(Some("bmp".to_string()), false)
            .unwrap();
        assert!(!bmp_bytes.is_empty());
        assert!(bmp_rep.data_base64.is_none());

        let (png_bytes, png_rep) = node
            .screen_snapshot_data_with_options(Some("png".to_string()), true)
            .unwrap();
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png_rep.data_base64.is_some());

        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_replay_and_snapshot_enforce_relative_containment() {
        let (node, dir) = test_node("rec_contain", None);
        for bad in ["../escape.trec", "sub/../../escape.trec", "\\rooted.trec"] {
            assert!(matches!(
                node.screen_recording_replay(bad.to_string(), 8),
                Err(CoreError::UnsafeFileName)
            ));
            assert!(matches!(
                node.screen_recording_snapshot_data(bad, None, None),
                Err(CoreError::UnsafeFileName)
            ));
        }

        #[cfg(unix)]
        {
            let outside =
                std::env::temp_dir().join(format!("tetherly-outside-{}.trec", std::process::id()));
            std::fs::write(&outside, b"bad").unwrap();
            let link = dir.join("escape.trec");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(matches!(
                node.screen_recording_replay("escape.trec".to_string(), 8),
                Err(CoreError::UnsafeFileName)
            ));
            assert!(matches!(
                node.screen_recording_snapshot_data("escape.trec", None, None),
                Err(CoreError::UnsafeFileName)
            ));
            let _ = std::fs::remove_file(&outside);
        }

        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn recording_replay_truncates_at_limit_and_offloads_async() {
        let (node, dir) = test_node("rec_replay_break", None);
        let rec_dir = dir.join("recordings");
        std::fs::create_dir_all(&rec_dir).unwrap();
        let rec_path = rec_dir.join("sample.trec");
        let rect = tetherly_core::ScreenRect::new(0, 0, 4, 4).unwrap();
        let frame0 = ScreenFrame::raw(
            1,
            rect,
            tetherly_core::PixelFormat::Bgra8,
            vec![7u8; 4 * 4 * 4],
        )
        .unwrap();
        let meta = ScreenRecordingMeta::from_frame(&frame0, 1000);
        let file = std::fs::File::create(&rec_path).unwrap();
        let mut w = ScreenRecordingWriter::new(meta, std::io::BufWriter::new(file)).unwrap();
        for seq in 1..=5u64 {
            let f = ScreenFrame::raw(
                seq,
                rect,
                tetherly_core::PixelFormat::Bgra8,
                vec![seq as u8; 4 * 4 * 4],
            )
            .unwrap();
            w.append(&f, 1000 + seq * 100).unwrap();
        }
        w.finish().unwrap();

        let rep = node
            .screen_recording_replay_async("recordings/sample.trec".to_string(), 2)
            .await
            .unwrap();
        assert_eq!(rep.records_returned, 2);
        assert!(rep.truncated);

        node.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
