// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

const MAX_CONCURRENT_SNAPSHOT_JOBS: usize = 2;

fn snapshot_semaphore() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    SEM.get_or_init(|| {
        std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_SNAPSHOT_JOBS))
    })
}

async fn run_blocking_snapshot<F, T>(f: F) -> Result<T, UiResponse>
where
    F: FnOnce() -> Result<T, CoreError> + Send + 'static,
    T: Send + 'static,
{
    run_blocking_snapshot_with_semaphore(snapshot_semaphore().clone(), f).await
}

async fn run_blocking_snapshot_with_semaphore<F, T>(
    semaphore: std::sync::Arc<tokio::sync::Semaphore>,
    f: F,
) -> Result<T, UiResponse>
where
    F: FnOnce() -> Result<T, CoreError> + Send + 'static,
    T: Send + 'static,
{
    let permit = semaphore
        .acquire_owned()
        .await
        .map_err(|_| error(ErrorCode::Internal, "snapshot semaphore closed"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .map_err(|e| error(ErrorCode::Internal, format!("snapshot task panicked: {e}")))?
    .map_err(core_error)
}

/// `GET /screen` (§167): full aggregate streaming status.
pub(super) async fn get_screen_status(node: &Node) -> Handled {
    Ok(json(
        200,
        &crate::apiv1::model::screen_status_of(node.screen_status_report().await),
    ))
}

/// `GET /remote/session/audio`: bidirectional screen audio status & counters.
pub(super) async fn get_remote_session_audio(node: &Node) -> Handled {
    Ok(json(200, &node.remote_session_audio_status()))
}

/// `PATCH /remote/session/audio`: toggle screen audio enabled/muted state.
pub(super) async fn patch_remote_session_audio(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<RemoteSessionAudioPatch>(body)?;
    Ok(json(200, &node.patch_remote_session_audio(patch)))
}

/// `GET /screen/frame` (ADR-138): long-poll for the latest decoded RGBA8 viewer
/// frame newer than `?after_seq=` (`?timeout_ms=`, max 5000ms).
///
/// Body layout when a newer frame is ready (`200 application/octet-stream`):
/// `[seq: u64 LE][w: u32 LE][h: u32 LE][RGBA8 pixels]`.
/// Returns `204 No Content` when no newer uncompressed frame arrives before
/// the deadline.
pub(super) async fn get_screen_frame(node: &Node, query: Option<&str>) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let after_seq = qmap
        .get("after_seq")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let timeout_ms = qmap
        .get("timeout_ms")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(200)
        .min(5000);
    let Some(pkt) = node
        .wait_screen_frame_rgba(after_seq, std::time::Duration::from_millis(timeout_ms))
        .await
    else {
        return Ok(no_content());
    };
    let seq = u64::from_le_bytes(pkt[0..8].try_into().unwrap_or([0; 8]));
    let width = u32::from_le_bytes(pkt[8..12].try_into().unwrap_or([0; 4]));
    let height = u32::from_le_bytes(pkt[12..16].try_into().unwrap_or([0; 4]));
    Ok(versioned(
        UiResponse::new(200, "application/octet-stream", pkt)
            .with_header("X-Frame-Seq", seq.to_string())
            .with_header("X-Frame-Width", width.to_string())
            .with_header("X-Frame-Height", height.to_string()),
    ))
}

/// `GET /screen/frame/h264` (ADR-138): long-poll for the latest encoded H.264
/// Annex-B viewer chunk newer than `?after_seq=` (`?timeout_ms=`, max 5000ms).
///
/// Returns `200 application/octet-stream` when a newer chunk is ready, or
/// `204 No Content` on timeout.
pub(super) async fn get_screen_frame_h264(node: &Node, query: Option<&str>) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let after_seq = qmap
        .get("after_seq")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let timeout_ms = qmap
        .get("timeout_ms")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(200)
        .min(5000);
    let Some(pkt) = node
        .wait_screen_h264_chunk(after_seq, std::time::Duration::from_millis(timeout_ms))
        .await
    else {
        return Ok(no_content());
    };
    Ok(versioned(UiResponse::new(
        200,
        "application/octet-stream",
        pkt,
    )))
}

// ==== §167: screen streaming handlers ====

/// `POST /screen/start` (§167): body `{peer}` optional.
pub(super) async fn post_screen_start(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenStartRequest>(body)?;
    match node.screen_start_reported(req.peer.as_deref()).await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_control_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /screen/switch` (§167): body `{display_id}` required (0-255).
pub(super) async fn post_screen_switch(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenSwitchRequest>(body)?;
    let Some(display_id) = req.display_id else {
        return Err(error(
            ErrorCode::BadRequest,
            "missing required field: display_id (expected integer 0-255)",
        ));
    };
    match node.screen_switch_display(display_id).await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_displays_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/privacy` (§167): body `{enabled, lock_input}`; enabled required.
pub(super) async fn patch_screen_privacy(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenPrivacyPatch>(body)?;
    let Some(enabled) = patch.enabled else {
        return Err(error(
            ErrorCode::BadRequest,
            "missing required field: enabled (expected boolean true/false)",
        ));
    };
    match node
        .screen_set_privacy_mode(enabled, patch.lock_input.unwrap_or(false))
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_privacy_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /screen/recording/start` (§167): body `{path}` optional.
pub(super) async fn post_screen_recording_start(
    node: &Node,
    body: &[u8],
    include_path: bool,
) -> Handled {
    let req = parse_body::<ScreenRecordingStartRequest>(body)?;
    match node.screen_start_recording(req.path).await {
        Ok(rep) => Ok(json(
            200,
            &crate::apiv1::model::screen_recording_of(rep, include_path),
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `GET /screen/recording/replay` (§167): `?path=` required, `limit` default 32.
pub(super) async fn get_screen_recording_replay(
    node: &Node,
    query: Option<&str>,
    include_path: bool,
) -> Handled {
    if query.is_some_and(|q| crate::uihttp::query_has_duplicate_key(q, "path")) {
        return Err(error(
            ErrorCode::BadRequest,
            "duplicate recording path query parameter",
        ));
    }
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let Some(path) = qmap.get("path").cloned().filter(|p| !p.trim().is_empty()) else {
        return Err(error(
            ErrorCode::BadRequest,
            "recording replay requires a ?path= parameter",
        ));
    };
    let limit = qmap
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(32);
    let node_bg = node.clone_handle();
    let rep = run_blocking_snapshot(move || node_bg.screen_recording_replay(path, limit)).await?;
    Ok(json(
        200,
        &crate::apiv1::model::screen_recording_replay_of(rep, include_path),
    ))
}

/// `GET|POST /screen/recording/snapshot` (§167): `path` required; `format=bmp`
/// streams binary, otherwise JSON.
pub(super) async fn screen_recording_snapshot(
    node: &Node,
    query: Option<&str>,
    body: &[u8],
    allow_output: bool,
    include_path: bool,
) -> Handled {
    if query.is_some_and(|q| crate::uihttp::query_has_duplicate_key(q, "path")) {
        return Err(error(
            ErrorCode::BadRequest,
            "duplicate recording path query parameter",
        ));
    }
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let req = parse_body::<ScreenRecordingSnapshotRequest>(body)?;
    let q_str = |k: &str| qmap.get(k).cloned();
    let Some(path) = req
        .path
        .clone()
        .or_else(|| q_str("path"))
        .filter(|p| !p.trim().is_empty())
    else {
        return Err(error(
            ErrorCode::BadRequest,
            "recording snapshot requires a path parameter or JSON body",
        ));
    };
    let frame = req
        .frame
        .or_else(|| q_str("frame").and_then(|s| s.parse().ok()));
    let pts = req
        .pts
        .or_else(|| q_str("pts").and_then(|s| s.parse().ok()));
    let out = req.out.clone().or_else(|| q_str("out"));
    if out.is_some() && !allow_output {
        return Err(error(
            ErrorCode::Forbidden,
            "recording snapshot output requires POST with an admin token",
        ));
    }
    let format = req.format.clone().or_else(|| q_str("format"));
    if format.as_deref().map(|f| f.eq_ignore_ascii_case("bmp")) == Some(true) {
        let node_bg = node.clone_handle();
        let path_bg = path.clone();
        let (bytes, mut report) = run_blocking_snapshot(move || {
            node_bg.screen_recording_snapshot_data_with_options(&path_bg, frame, pts, false)
        })
        .await?;
        if allow_output {
            if let Some(export_file) = create_screen_export(node, out.as_deref())? {
                export_file.write_and_commit(&bytes, "cannot write recording export")?;
                report.path = out;
                report.data_base64 = None;
            }
        }
        Ok(UiResponse::new(200, "image/bmp", bytes))
    } else {
        if allow_output && out.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) {
            return Err(error(
                ErrorCode::BadRequest,
                "recording export output requires format=bmp",
            ));
        }
        let node_bg = node.clone_handle();
        let path_bg = path.clone();
        let rep =
            run_blocking_snapshot(move || node_bg.screen_recording_snapshot(&path_bg, frame, pts))
                .await?;
        Ok(json(
            200,
            &crate::apiv1::model::screen_snapshot_of(rep, include_path),
        ))
    }
}

/// `POST /screen/playback/start` (§167): body `{path, speed, loop}`; path required.
pub(super) async fn post_screen_playback_start(
    node: &Node,
    body: &[u8],
    include_path: bool,
) -> Handled {
    let req = parse_body::<ScreenPlaybackStartRequest>(body)?;
    let Some(path) = req.path.clone().filter(|p| !p.trim().is_empty()) else {
        return Err(error(
            ErrorCode::BadRequest,
            "playback requires a path parameter or JSON body",
        ));
    };
    match node
        .screen_playback_start(path, req.speed, req.loop_enabled)
        .await
    {
        Ok(rep) => Ok(json(
            200,
            &crate::apiv1::model::screen_playback_of(rep, include_path),
        )),
        Err(e) => Err(core_error(e)),
    }
}

pub(super) struct ScreenExportFile {
    file: Option<std::fs::File>,
    path: std::path::PathBuf,
    committed: bool,
}

impl ScreenExportFile {
    pub(super) fn write_and_commit(
        mut self,
        bytes: &[u8],
        context: &str,
    ) -> Result<(), UiResponse> {
        use std::io::Write;
        if let Some(mut f) = self.file.take() {
            f.write_all(bytes)
                .map_err(|e| error(ErrorCode::Internal, format!("{context}: {e}")))?;
            f.flush()
                .map_err(|e| error(ErrorCode::Internal, format!("{context}: {e}")))?;
        }
        self.committed = true;
        Ok(())
    }
}

impl Drop for ScreenExportFile {
    fn drop(&mut self) {
        if !self.committed {
            drop(self.file.take());
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(super) fn create_screen_export(
    node: &Node,
    out: Option<&str>,
) -> Result<Option<ScreenExportFile>, UiResponse> {
    let Some(raw) = out.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.contains('/') || raw.contains('\\') {
        return Err(error(
            ErrorCode::BadRequest,
            "export output must be a filename",
        ));
    }
    let path = std::path::Path::new(raw);
    let mut components = path.components();
    let is_single_filename = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none();
    if path.is_absolute() || !is_single_filename || raw == "." || raw == ".." {
        return Err(error(
            ErrorCode::BadRequest,
            "export output must be a safe filename",
        ));
    }
    let data_dir = std::fs::canonicalize(node.data_dir()).map_err(|e| {
        error(
            ErrorCode::Internal,
            format!("cannot resolve node data directory: {e}"),
        )
    })?;
    let dir = node.data_dir().join("exports");
    let canonical_dir = crate::store::ensure_private_dir(&dir).map_err(|e| {
        error(
            ErrorCode::Forbidden,
            format!("export directory is not private: {e}"),
        )
    })?;
    if !canonical_dir.starts_with(&data_dir) {
        return Err(error(
            ErrorCode::Forbidden,
            "export directory is outside the node data directory",
        ));
    }
    let destination = canonical_dir.join(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&destination).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            error(ErrorCode::Conflict, "export output already exists")
        } else {
            error(
                ErrorCode::Internal,
                format!("cannot create export output: {e}"),
            )
        }
    })?;
    Ok(Some(ScreenExportFile {
        file: Some(file),
        path: destination,
        committed: false,
    }))
}

/// `GET /screen/snapshot` (§167): `?format=` only; no frame → 503.
pub(super) async fn get_screen_snapshot(
    node: &Node,
    query: Option<&str>,
    include_path: bool,
) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    if qmap.get("out").is_some_and(|out| !out.trim().is_empty()) {
        return Err(error(
            ErrorCode::Forbidden,
            "screen snapshot output requires a POST export request",
        ));
    }
    let format = qmap.get("format").cloned();
    if format.as_deref().map(|f| f.eq_ignore_ascii_case("bmp")) == Some(true) {
        let node_bg = node.clone_handle();
        let (bytes, _) = run_blocking_snapshot(move || {
            node_bg.screen_snapshot_data_with_options(Some("bmp".to_string()), false)
        })
        .await?;
        Ok(UiResponse::new(200, "image/bmp", bytes))
    } else {
        let node_bg = node.clone_handle();
        let rep = run_blocking_snapshot(move || node_bg.screen_snapshot(format)).await?;
        Ok(json(
            200,
            &crate::apiv1::model::screen_snapshot_of(rep, include_path),
        ))
    }
}

/// `POST /screen/snapshot`: body `{format, out}`. The output path is passed to
/// the runtime export guard; GET remains side-effect free.
pub(super) async fn post_screen_snapshot(node: &Node, body: &[u8], include_path: bool) -> Handled {
    let req = parse_body::<ScreenSnapshotRequest>(body)?;
    let Some(out) = req.out.filter(|path| !path.trim().is_empty()) else {
        return Err(error(
            ErrorCode::BadRequest,
            "screen snapshot export requires out",
        ));
    };
    let format = req.format.unwrap_or_else(|| "bmp".to_string());
    if !matches!(format.to_ascii_lowercase().as_str(), "bmp" | "png" | "raw") {
        return Err(error(
            ErrorCode::BadRequest,
            "screen snapshot export format must be bmp, png, or raw",
        ));
    }
    let node_bg = node.clone_handle();
    let (bytes, report) = run_blocking_snapshot(move || {
        node_bg.screen_snapshot_data_with_options(Some(format), false)
    })
    .await?;
    let export_file = create_screen_export(node, Some(&out))?
        .ok_or_else(|| error(ErrorCode::BadRequest, "screen snapshot export requires out"))?;
    export_file.write_and_commit(&bytes, "cannot write screen snapshot export")?;
    let mut report = crate::apiv1::model::screen_snapshot_of(report, include_path);
    report.path = Some(out);
    report.data_base64 = None;
    Ok(json(200, &report))
}

pub(super) fn screen_laser_report_of(node: &Node) -> ScreenLaserReport {
    let rep = node.screen_annotation_report();
    ScreenLaserReport {
        laser_active: rep.laser_active,
        laser: rep.laser.map(crate::apiv1::model::laser_pointer_dto_of),
        laser_updates_total: rep.laser_updates_total,
        timestamp_ms: rep.timestamp_ms,
    }
}

/// `POST /screen/laser` (§167): body `{x, y, active, color, color_rgb, radius}`.
pub(super) async fn post_screen_laser(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenLaserPatch>(body)?;
    let color_rgb = patch.color_rgb.unwrap_or_else(|| {
        patch
            .color
            .as_deref()
            .and_then(parse_hex_rgb)
            .unwrap_or([255, 30, 30])
    });
    let state = tetherly_core::LaserPointerState {
        x: patch.x.unwrap_or(0),
        y: patch.y.unwrap_or(0),
        active: patch.active.unwrap_or(true),
        color_rgb,
        radius: patch.radius.unwrap_or(12),
    };
    node.screen_set_laser_pointer(state)
        .await
        .map_err(core_error)?;
    Ok(json(200, &screen_laser_report_of(node)))
}

/// Strips `#` and parses exactly six hex digits into an RGB triple.
pub(super) fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Parses a legacy `"x,y"` coordinate string.
pub(super) fn parse_coord_str(s: &str) -> Option<(u16, u16)> {
    let mut it = s.trim().split(',');
    let x = it.next()?.trim().parse().ok()?;
    let y = it.next()?.trim().parse().ok()?;
    Some((x, y))
}

pub(super) fn parse_points_str(s: &str) -> Vec<(u16, u16)> {
    s.split(';')
        .filter_map(|pair| {
            let mut it = pair.split(',');
            let x = it.next()?.trim().parse().ok()?;
            let y = it.next()?.trim().parse().ok()?;
            Some((x, y))
        })
        .collect()
}

/// `POST /screen/annotation` (§167): builds an `AnnotationItem` with legacy
/// kind dispatch (`stroke|polyline|line`, `rect|box`, `arrow`, `text|note`).
pub(super) async fn post_screen_annotation(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenAnnotationCreateRequest>(body)?;
    let kind_str = req
        .kind
        .clone()
        .unwrap_or_else(|| "stroke".to_string())
        .to_lowercase();
    let points = req.points.clone().unwrap_or_else(|| {
        req.points_str
            .as_deref()
            .map(parse_points_str)
            .unwrap_or_default()
    });
    let color_rgb = req
        .color_rgb
        .or_else(|| req.color.as_deref().and_then(parse_hex_rgb))
        .unwrap_or([255, 0, 0]);
    let kind = match kind_str.as_str() {
        "stroke" | "polyline" | "line" => {
            if points.is_empty() {
                return Err(error(
                    ErrorCode::BadRequest,
                    "stroke annotation requires non-empty points",
                ));
            }
            tetherly_core::screen::AnnotationKind::Stroke { points }
        }
        "rect" | "box" => {
            let w = req.w.unwrap_or(0);
            let h = req.h.unwrap_or(0);
            if w == 0 || h == 0 {
                return Err(error(
                    ErrorCode::BadRequest,
                    "rect annotation requires non-zero width and height",
                ));
            }
            tetherly_core::screen::AnnotationKind::Rect {
                x: req.x.unwrap_or(0),
                y: req.y.unwrap_or(0),
                w,
                h,
            }
        }
        "arrow" => {
            let from = req
                .from
                .or_else(|| req.from_str.as_deref().and_then(parse_coord_str))
                .unwrap_or((0, 0));
            let to = req
                .to
                .or_else(|| req.to_str.as_deref().and_then(parse_coord_str))
                .unwrap_or((0, 0));
            if from == to {
                return Err(error(
                    ErrorCode::BadRequest,
                    "arrow requires distinct from and to points",
                ));
            }
            tetherly_core::screen::AnnotationKind::Arrow { from, to }
        }
        "text" | "note" => {
            let text = req.text.clone().unwrap_or_default();
            if text.trim().is_empty() {
                return Err(error(
                    ErrorCode::BadRequest,
                    "text annotation requires non-empty text",
                ));
            }
            tetherly_core::screen::AnnotationKind::Text {
                x: req.x.unwrap_or(0),
                y: req.y.unwrap_or(0),
                text,
                scale: req.scale.unwrap_or(1),
            }
        }
        other => {
            return Err(error(
                ErrorCode::BadRequest,
                format!("unsupported annotation kind: {other}"),
            ));
        }
    };
    let item = tetherly_core::AnnotationItem {
        id: 0,
        author: req.author.unwrap_or_default(),
        kind,
        color_rgb,
        thickness: req.thickness.unwrap_or(3),
        alpha: req.alpha.unwrap_or(255),
        ttl_ms: req.ttl_ms.unwrap_or(0),
        created_at_ms: 0,
    };
    match node.screen_add_annotation(item).await {
        Ok(id) => {
            let rep = node.screen_annotation_report();
            Ok(json(
                200,
                &ScreenAnnotationAdded {
                    id,
                    report: crate::apiv1::model::screen_annotations_of(rep),
                },
            ))
        }
        Err(e) => Err(core_error(e)),
    }
}

pub(super) fn screen_annotations_now(node: &Node) -> ScreenAnnotations {
    crate::apiv1::model::screen_annotations_of(node.screen_annotation_report())
}

/// `POST /screen/whiteboard/undo` (§167): body `{author}` optional.
pub(super) async fn post_screen_whiteboard_undo(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenAuthorRequest>(body)?;
    match node.screen_whiteboard_undo(req.author.as_deref()).await {
        Ok(undone) => Ok(json(
            200,
            &ScreenWhiteboardUndoReport {
                undone: undone.map(crate::apiv1::model::annotation_item_dto),
                report: screen_annotations_now(node),
            },
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /screen/whiteboard/redo` (§167): body `{author}` optional.
pub(super) async fn post_screen_whiteboard_redo(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenAuthorRequest>(body)?;
    match node.screen_whiteboard_redo(req.author.as_deref()).await {
        Ok(redone) => Ok(json(
            200,
            &ScreenWhiteboardRedoReport {
                redone: redone.map(crate::apiv1::model::annotation_item_dto),
                report: screen_annotations_now(node),
            },
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `GET /screen/whiteboard/export` (§167): pure snapshot only.
pub(super) async fn get_screen_whiteboard_export(node: &Node, query: Option<&str>) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    if qmap.get("out").is_some_and(|out| !out.trim().is_empty()) {
        return Err(error(
            ErrorCode::Forbidden,
            "whiteboard export output requires a POST export request",
        ));
    }
    match node.screen_whiteboard_export() {
        Ok(snapshot) => Ok(json(
            200,
            &ScreenWhiteboardExportReport {
                export: crate::apiv1::model::whiteboard_snapshot_dto_of(snapshot),
                report: screen_annotations_now(node),
            },
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /screen/whiteboard/export`: body `{out}`. The handler reserves the
/// destination atomically before serializing into its open file handle.
pub(super) async fn post_screen_whiteboard_export(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenWhiteboardExportRequest>(body)?;
    let Some(out) = req.out.filter(|path| !path.trim().is_empty()) else {
        return Err(error(
            ErrorCode::BadRequest,
            "whiteboard export requires out",
        ));
    };
    let snapshot = node.screen_whiteboard_export().map_err(core_error)?;
    let dto = crate::apiv1::model::whiteboard_snapshot_dto_of(snapshot);
    let bytes = serde_json::to_vec_pretty(&dto)
        .map_err(|e| error(ErrorCode::Internal, format!("cannot encode export: {e}")))?;
    let export_file = create_screen_export(node, Some(&out))?
        .ok_or_else(|| error(ErrorCode::BadRequest, "whiteboard export requires out"))?;
    export_file.write_and_commit(&bytes, "cannot write export")?;
    Ok(json(
        200,
        &ScreenWhiteboardExportReport {
            export: dto,
            report: screen_annotations_now(node),
        },
    ))
}

/// `POST /screen/whiteboard/import` (§167): body `{snapshot|items|file, replace}`.
pub(super) async fn post_screen_whiteboard_import(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenWhiteboardImportRequest>(body)?;
    let snapshot = if let Some(snap) = req.snapshot {
        crate::apiv1::model::whiteboard_snapshot_runtime(snap)
    } else if let Some(items) = req.items {
        tetherly_core::WhiteboardSnapshot {
            version: 1,
            created_at_ms: 0,
            session_id: "import".to_string(),
            active_items: items
                .into_iter()
                .map(crate::apiv1::model::annotation_item_runtime)
                .collect(),
            total_added_counter: 0,
        }
    } else if let Some(file) = req.file {
        // Validate BEFORE reading: reject traversal, absolute paths, and
        // Windows rooted (`\...`) / drive-relative (`C:...`) paths, then
        // confine resolved imports to the daemon's `data_dir`.
        let p = std::path::Path::new(&file);
        if file.contains("..")
            || p.is_absolute()
            || file.starts_with('/')
            || file.starts_with('\\')
            || file.contains(':')
            || p.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(error(ErrorCode::BadRequest, "path traversal rejected"));
        }
        let base_canon = node
            .data_dir()
            .canonicalize()
            .map_err(|e| error(ErrorCode::Internal, format!("cannot resolve data dir: {e}")))?;
        let candidate = base_canon.join(p);
        let resolved = candidate
            .canonicalize()
            .map_err(|_| error(ErrorCode::BadRequest, "path traversal rejected"))?;
        if !resolved.starts_with(&base_canon) {
            return Err(error(ErrorCode::BadRequest, "path traversal rejected"));
        }
        let meta = std::fs::metadata(&resolved)
            .map_err(|e| error(ErrorCode::BadRequest, format!("failed to read {file}: {e}")))?;
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            return Err(error(
                ErrorCode::BadRequest,
                "whiteboard import file must be a regular file <= 1 MiB",
            ));
        }
        let raw = std::fs::read(&resolved)
            .map_err(|e| error(ErrorCode::BadRequest, format!("failed to read {file}: {e}")))?;
        let dto: tetherly_api::WhiteboardSnapshotDto = serde_json::from_slice(&raw)
            .map_err(|e| error(ErrorCode::BadRequest, format!("bad snapshot json: {e}")))?;
        crate::apiv1::model::whiteboard_snapshot_runtime(dto)
    } else {
        return Err(error(
            ErrorCode::BadRequest,
            "missing snapshot, items or file",
        ));
    };
    match node
        .screen_whiteboard_import(snapshot, req.replace.unwrap_or(false))
        .await
    {
        Ok(count) => Ok(json(
            200,
            &ScreenWhiteboardImportReport {
                imported_count: count,
                report: screen_annotations_now(node),
            },
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/whiteboard/policy` (§167): sparse; absent fields keep current.
pub(super) async fn patch_screen_whiteboard_policy(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenWhiteboardPolicyPatch>(body)?;
    let cur = node.screen_whiteboard_get_policy();
    let policy = tetherly_core::WhiteboardPolicy {
        read_only: patch.read_only.unwrap_or(cur.read_only),
        allow_peer_clear: patch.allow_peer_clear.unwrap_or(cur.allow_peer_clear),
        max_items: patch.max_items.unwrap_or(cur.max_items),
    };
    node.screen_whiteboard_set_policy(policy)
        .await
        .map_err(core_error)?;
    Ok(json(
        200,
        &ScreenWhiteboardPolicyView {
            policy: crate::apiv1::model::whiteboard_policy_dto_of(
                node.screen_whiteboard_get_policy(),
            ),
        },
    ))
}

/// `PATCH /screen/watermark` (§167): sparse `ScreenWatermarkUpdate`.
pub(super) async fn patch_screen_watermark(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenWatermarkPatch>(body)?;
    let update = crate::runtime::ScreenWatermarkUpdate {
        enabled: patch.enabled,
        host_enforced: patch.host_enforced,
        text_template: patch.text,
        opacity: patch.opacity,
        color_rgb: patch
            .color_rgb
            .or_else(|| patch.color.as_deref().and_then(parse_hex_rgb)),
        scale: patch.scale,
        pattern: patch.pattern,
        spacing_x: patch.spacing_x,
        spacing_y: patch.spacing_y,
    };
    match node.screen_set_watermark(update).await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_watermark_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /screen/watermark/enable` (§167): body `{host_enforced}` default false.
pub(super) async fn post_screen_watermark_enable(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenWatermarkEnableRequest>(body)?;
    match node
        .screen_enable_watermark(req.host_enforced.unwrap_or(false))
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_watermark_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

// ==== §167: screen mode-group PATCH handlers ====

/// Uniform mode parse for `FromStr` enums (invalid → 400).
pub(super) fn parse_screen_mode<T: std::str::FromStr>(s: &str, what: &str) -> Result<T, UiResponse>
where
    T::Err: std::fmt::Display,
{
    match s.parse::<T>() {
        Ok(m) => Ok(m),
        Err(e) => Err(error(
            ErrorCode::BadRequest,
            format!("invalid {what} mode: {e}"),
        )),
    }
}

/// `PATCH /screen/cursor` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_cursor(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenCursorPatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_cursor_of(node.screen_cursor_report()),
        ));
    };
    let Some(mode) = tetherly_core::ScreenCursorMode::parse(&mode_s) else {
        return Err(error(
            ErrorCode::BadRequest,
            "invalid cursor mode: expected decoupled, embedded, or hidden",
        ));
    };
    let rep = node.screen_set_cursor_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_cursor_of(rep)))
}

/// `PATCH /screen/trendline` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_trendline(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTrendlinePatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_trendline_of(node.screen_trendline_report()),
        ));
    };
    let mode = parse_screen_mode::<tetherly_core::ScreenTrendlineMode>(&mode_s, "trendline")?;
    let rep = node.screen_set_trendline_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_trendline_of(rep)))
}

/// `PATCH /screen/squelch` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_squelch(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenSquelchPatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_squelch_of(node.screen_squelch_report()),
        ));
    };
    let mode = parse_screen_mode::<tetherly_core::ScreenSquelchMode>(&mode_s, "squelch")?;
    let rep = node.screen_set_squelch_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_squelch_of(rep)))
}

/// `PATCH /screen/fec` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_fec(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenFecPatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_fec_of(node.screen_fec_report()),
        ));
    };
    let mode = parse_screen_mode::<tetherly_core::ScreenFecMode>(&mode_s, "fec")?;
    let rep = node.screen_set_fec_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_fec_of(rep)))
}

/// `PATCH /screen/pacer` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_pacer(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenPacerPatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_pacer_of(node.screen_pacer_report()),
        ));
    };
    let mode = parse_screen_mode::<tetherly_core::ScreenPacerMode>(&mode_s, "pacer")?;
    let rep = node.screen_set_pacer_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_pacer_of(rep)))
}

/// `PATCH /screen/harq` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_harq(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenHarqPatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_harq_of(node.screen_harq_report()),
        ));
    };
    let mode = parse_screen_mode::<tetherly_core::ScreenHarqMode>(&mode_s, "harq")?;
    let rep = node.screen_set_harq_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_harq_of(rep)))
}

/// `PATCH /screen/twcc` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_twcc(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTwccPatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_twcc_of(node.screen_twcc_report()),
        ));
    };
    let mode = parse_screen_mode::<tetherly_core::ScreenTwccMode>(&mode_s, "twcc")?;
    let rep = node.screen_set_twcc_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_twcc_of(rep)))
}

/// `PATCH /screen/sync` (§167): body `{mode, trigger}`; absent mode → report.
pub(super) async fn patch_screen_sync(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenSyncPatch>(body)?;
    let mode_opt = patch.mode.clone();
    if let Some(mode_s) = mode_opt {
        let mode = parse_screen_mode::<tetherly_core::ScreenAudioSyncMode>(&mode_s, "sync")?;
        node.screen_set_sync_mode(mode);
        return Ok(json(
            200,
            &crate::apiv1::model::screen_sync_of(node.screen_sync_report()),
        ));
    }
    if patch.trigger == Some(true) {
        let rep = node.trigger_screen_sync().await.map_err(core_error)?;
        return Ok(json(200, &crate::apiv1::model::screen_sync_of(rep)));
    }
    Ok(json(
        200,
        &crate::apiv1::model::screen_sync_of(node.screen_sync_report()),
    ))
}

/// `POST /screen/sync/trigger` (§167).
pub(super) async fn post_screen_sync_trigger(node: &Node) -> Handled {
    match node.trigger_screen_sync().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_sync_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/latency` (§167): body `{mode, reset}`; absent mode → report.
pub(super) async fn patch_screen_latency(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenLatencyPatch>(body)?;
    if let Some(mode_s) = patch.mode {
        let mode =
            parse_screen_mode::<tetherly_core::ScreenProfilerMode>(&mode_s, "latency profiler")?;
        node.screen_set_latency_mode(mode);
    }
    if patch.reset == Some(true) {
        let rep = node.screen_reset_latency().await.map_err(core_error)?;
        return Ok(json(200, &crate::apiv1::model::screen_latency_of(rep)));
    }
    Ok(json(
        200,
        &crate::apiv1::model::screen_latency_of(node.screen_latency_report()),
    ))
}

/// `DELETE /screen/latency` (§167): reset the profiler.
pub(super) async fn delete_screen_latency(node: &Node) -> Handled {
    match node.screen_reset_latency().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_latency_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tuning` (§167): body `{mode, reset}`; absent mode → report.
pub(super) async fn patch_screen_tuning(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTuningPatch>(body)?;
    if let Some(mode_s) = patch.mode {
        let mode = parse_screen_mode::<tetherly_core::ScreenTunerMode>(&mode_s, "tuning")?;
        let rep = node.screen_set_tuning_mode(mode).await;
        if patch.reset == Some(true) {
            let rep = node.screen_reset_tuning().await.map_err(core_error)?;
            return Ok(json(200, &crate::apiv1::model::screen_tuning_of(rep)));
        }
        return Ok(json(200, &crate::apiv1::model::screen_tuning_of(rep)));
    }
    if patch.reset == Some(true) {
        let rep = node.screen_reset_tuning().await.map_err(core_error)?;
        return Ok(json(200, &crate::apiv1::model::screen_tuning_of(rep)));
    }
    Ok(json(
        200,
        &crate::apiv1::model::screen_tuning_of(node.screen_tuning_report()),
    ))
}

/// `DELETE /screen/tuning` (§167): reset the autonomous tuner.
pub(super) async fn delete_screen_tuning(node: &Node) -> Handled {
    match node.screen_reset_tuning().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tuning_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/playout` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_playout(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenPlayoutPatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_playout_of(node.screen_playout_report()),
        ));
    };
    let Some(mode) = tetherly_core::ScreenPlayoutMode::parse(&mode_s) else {
        return Err(error(
            ErrorCode::BadRequest,
            "invalid playout mode: expected adaptive, zerolatency, or smooth",
        ));
    };
    let rep = node.screen_set_playout_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_playout_of(rep)))
}

/// `PATCH /screen/matrix` (§167): body `{mode}`; absent → current report.
pub(super) async fn patch_screen_matrix(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenMatrixModePatch>(body)?;
    let Some(mode_s) = patch.mode else {
        return Ok(json(
            200,
            &crate::apiv1::model::screen_matrix_of(node.screen_matrix_report()),
        ));
    };
    let Some(mode) = tetherly_core::ScreenMatrixMode::from_str_loose(&mode_s) else {
        return Err(error(
            ErrorCode::BadRequest,
            "invalid matrix mode: expected auto, conservative, or manual",
        ));
    };
    let rep = node.screen_set_matrix_mode(mode);
    Ok(json(200, &crate::apiv1::model::screen_matrix_of(rep)))
}

/// `PATCH /screen/color` (§167): body `{mode, threshold}`; mode defaults `full`.
pub(super) async fn patch_screen_color(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenColorPatch>(body)?;
    let mode_s = patch.mode.unwrap_or_else(|| "full".to_string());
    let mode = parse_screen_mode::<tetherly_core::ScreenColorMode>(&mode_s, "color")?;
    match node.screen_set_color_mode(mode, patch.threshold).await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_color_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/color` (§167): reset to full color.
pub(super) async fn delete_screen_color(node: &Node) -> Handled {
    match node.screen_reset_color_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_color_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/delta` (§167): body `{enabled, keyframe_interval}`; enabled default true.
pub(super) async fn patch_screen_delta(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenDeltaPatch>(body)?;
    match node
        .screen_set_delta_mode(patch.enabled.unwrap_or(true), patch.keyframe_interval)
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_delta_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/delta` (§167): reset delta streaming.
pub(super) async fn delete_screen_delta(node: &Node) -> Handled {
    match node.screen_reset_delta_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_delta_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/metric` (§167): body `{enabled, sample_interval}`; enabled default true.
pub(super) async fn patch_screen_metric(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenQualityMetricPatch>(body)?;
    match node
        .screen_set_quality_metric_mode(patch.enabled.unwrap_or(true), patch.sample_interval)
        .await
    {
        Ok(rep) => Ok(json(
            200,
            &crate::apiv1::model::screen_quality_metric_of(rep),
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/metric` (§167): reset the PSNR/SSIM sampler.
pub(super) async fn delete_screen_metric(node: &Node) -> Handled {
    match node.screen_reset_quality_metric_mode().await {
        Ok(rep) => Ok(json(
            200,
            &crate::apiv1::model::screen_quality_metric_of(rep),
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/qoe` (§167): body `{mode, target_psnr_db, target_ssim_pct}`; mode default `balanced`.
pub(super) async fn patch_screen_qoe(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenQoePatch>(body)?;
    let mode_s = patch.mode.unwrap_or_else(|| "balanced".to_string());
    let mode = parse_screen_mode::<tetherly_core::ScreenQoeMode>(&mode_s, "qoe")?;
    match node
        .screen_set_qoe_mode(mode, patch.target_psnr_db, patch.target_ssim_pct)
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_qoe_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/qoe` (§167): reset QoE governor.
pub(super) async fn delete_screen_qoe(node: &Node) -> Handled {
    match node.screen_reset_qoe_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_qoe_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/pir` (§167): body `{mode, bands}`; mode default `continuous`.
pub(super) async fn patch_screen_pir(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenPirPatch>(body)?;
    let mode_s = patch.mode.unwrap_or_else(|| "continuous".to_string());
    let mode = parse_screen_mode::<tetherly_core::ScreenPirMode>(&mode_s, "pir")?;
    match node.screen_set_pir_mode(mode, patch.bands).await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_pir_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/pir` (§167): reset PIR.
pub(super) async fn delete_screen_pir(node: &Node) -> Handled {
    match node.screen_reset_pir_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_pir_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/motion` (§167): body `{enabled, max_displacement}`; defaults true / 64.
pub(super) async fn patch_screen_motion(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenMotionPatch>(body)?;
    match node
        .screen_set_motion_mode(
            patch.enabled.unwrap_or(true),
            patch
                .max_displacement
                .unwrap_or(tetherly_core::SCREEN_MOTION_DEFAULT_MAX_DISPLACEMENT),
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_motion_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/motion` (§167): reset frame-motion pipeline.
pub(super) async fn delete_screen_motion(node: &Node) -> Handled {
    match node.screen_reset_motion_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_motion_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/roi` (§167): body `{x, y, w, h, zoom_percent}` (legacy defaults 0).
pub(super) async fn patch_screen_roi(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenRoiPatch>(body)?;
    match node
        .screen_set_roi(
            patch.x.unwrap_or(0),
            patch.y.unwrap_or(0),
            patch.w.unwrap_or(0),
            patch.h.unwrap_or(0),
            patch.zoom_percent,
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_roi_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/roi` (§167): reset ROI viewport.
pub(super) async fn delete_screen_roi(node: &Node) -> Handled {
    match node.screen_reset_roi().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_roi_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/focus` (§167): body `{enabled, mode, radius, peripheral_skip_ratio, box_*}`.
pub(super) async fn patch_screen_focus(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenFocusPatch>(body)?;
    let mode = match patch.mode.as_deref() {
        Some(s) => tetherly_core::ScreenFocusMode::from_str_loose(s),
        None => None,
    };
    let box_coords = match (patch.box_x, patch.box_y, patch.box_w, patch.box_h) {
        (Some(x), Some(y), Some(w), Some(h)) => Some((x, y, w, h)),
        _ => None,
    };
    match node
        .screen_set_focus_mode(
            patch.enabled.unwrap_or(true),
            mode,
            patch.radius,
            patch.peripheral_skip_ratio,
            box_coords,
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_focus_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/focus` (§167): reset focus region.
pub(super) async fn delete_screen_focus(node: &Node) -> Handled {
    match node.screen_reset_focus_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_focus_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile` (§167): body `{enabled, tile_size}`; defaults true / 64.
pub(super) async fn patch_screen_tile(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTilePatch>(body)?;
    match node
        .screen_set_tile_mode(
            patch.enabled.unwrap_or(true),
            patch
                .tile_size
                .unwrap_or(tetherly_core::SCREEN_TILE_DEFAULT_SIZE),
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile` (§167): reset tile mode.
pub(super) async fn delete_screen_tile(node: &Node) -> Handled {
    match node.screen_reset_tile_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/cache` (§167): body `{enabled, max_entries}`; defaults true / 512.
pub(super) async fn patch_screen_tile_cache(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTileCachePatch>(body)?;
    match node
        .screen_set_tile_cache_mode(
            patch.enabled.unwrap_or(true),
            patch
                .max_entries
                .unwrap_or(tetherly_core::SCREEN_TILE_CACHE_DEFAULT_MAX_ENTRIES),
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_cache_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/cache` (§167): reset tile cache.
pub(super) async fn delete_screen_tile_cache(node: &Node) -> Handled {
    match node.screen_reset_tile_cache_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_cache_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/palette` (§167): body `{enabled, max_colors, enable_rle}`.
pub(super) async fn patch_screen_tile_palette(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTilePalettePatch>(body)?;
    match node
        .screen_set_tile_palette_mode(
            patch.enabled.unwrap_or(true),
            patch.max_colors,
            patch.enable_rle,
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_palette_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/palette` (§167): reset palette compression.
pub(super) async fn delete_screen_tile_palette(node: &Node) -> Handled {
    match node.screen_reset_tile_palette_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_palette_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/predict` (§167): body `{enabled, filter_mode, enable_rct}`.
pub(super) async fn patch_screen_tile_predict(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTilePredictPatch>(body)?;
    let filter_mode = patch
        .filter_mode
        .as_deref()
        .and_then(tetherly_core::ScreenTilePredictFilter::from_str_loose);
    match node
        .screen_set_tile_predict_mode(patch.enabled.unwrap_or(true), filter_mode, patch.enable_rct)
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_predict_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/predict` (§167): reset predictive filter.
pub(super) async fn delete_screen_tile_predict(node: &Node) -> Handled {
    match node.screen_reset_tile_predict_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_predict_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/present` (§167): body `{enabled, vsync_mode, double_buffer, tear_prevention}`.
pub(super) async fn patch_screen_tile_present(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTilePresentPatch>(body)?;
    let vsync_mode = patch
        .vsync_mode
        .as_deref()
        .and_then(tetherly_core::ScreenTilePresentVsyncMode::from_str_loose);
    match node
        .screen_set_tile_present_mode(
            patch.enabled.unwrap_or(true),
            vsync_mode,
            patch.double_buffer,
            patch.tear_prevention,
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_present_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/present` (§167): reset present pipeline.
pub(super) async fn delete_screen_tile_present(node: &Node) -> Handled {
    match node.screen_reset_tile_present_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_present_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/nack` (§167): body `{enabled, timeout_ms, max_retries}`.
pub(super) async fn patch_screen_tile_nack(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTileNackPatch>(body)?;
    match node
        .screen_set_tile_nack_mode(
            patch.enabled.unwrap_or(true),
            patch.timeout_ms,
            patch.max_retries,
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_nack_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/nack` (§167): reset tile NACK.
pub(super) async fn delete_screen_tile_nack(node: &Node) -> Handled {
    match node.screen_reset_tile_nack_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_nack_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/saliency` (§167): body `{enabled, high_threshold, low_threshold, drop_background_on_congestion}`.
pub(super) async fn patch_screen_tile_saliency(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTileSaliencyPatch>(body)?;
    match node
        .screen_set_tile_saliency_mode(
            patch.enabled.unwrap_or(true),
            patch.high_threshold,
            patch.low_threshold,
            patch.drop_background_on_congestion,
        )
        .await
    {
        Ok(rep) => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_saliency_of(rep),
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/saliency` (§167): reset saliency tiering.
pub(super) async fn delete_screen_tile_saliency(node: &Node) -> Handled {
    match node.screen_reset_tile_saliency_mode().await {
        Ok(rep) => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_saliency_of(rep),
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/lod` (§167): body `{enabled, max_lod, auto_lod_on_congestion}`.
pub(super) async fn patch_screen_tile_lod(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTileLodPatch>(body)?;
    match node
        .screen_set_tile_lod_mode(
            patch.enabled.unwrap_or(true),
            patch.max_lod,
            patch.auto_lod_on_congestion,
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_lod_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/lod` (§167): reset tile LOD.
pub(super) async fn delete_screen_tile_lod(node: &Node) -> Handled {
    match node.screen_reset_tile_lod_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_lod_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/batch` (§167): body `{enabled, target_chunk_bytes, pacing_interval_us}`.
pub(super) async fn patch_screen_tile_batch(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTileBatchPatch>(body)?;
    match node
        .screen_set_tile_batch_mode(
            patch.enabled.unwrap_or(true),
            patch.target_chunk_bytes,
            patch.pacing_interval_us,
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_batch_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/batch` (§167): reset tile batching.
pub(super) async fn delete_screen_tile_batch(node: &Node) -> Handled {
    match node.screen_reset_tile_batch_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_batch_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/tile/motion` (§167): body `{enabled, max_displacement, min_match_ratio}`.
pub(super) async fn patch_screen_tile_motion(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenTileMotionPatch>(body)?;
    match node
        .screen_set_tile_motion_mode(
            patch.enabled.unwrap_or(true),
            patch.max_displacement,
            patch.min_match_ratio,
        )
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_motion_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/tile/motion` (§167): reset tile motion matching.
pub(super) async fn delete_screen_tile_motion(node: &Node) -> Handled {
    match node.screen_reset_tile_motion_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_tile_motion_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/ltr` (§167): body `{enabled, auto_interval}`; enabled default true.
pub(super) async fn patch_screen_ltr(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenLtrPatch>(body)?;
    match node
        .screen_set_ltr_mode(patch.enabled.unwrap_or(true), patch.auto_interval)
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_ltr_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/ltr` (§167): reset LTR.
pub(super) async fn delete_screen_ltr(node: &Node) -> Handled {
    match node.screen_reset_ltr_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_ltr_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/svc` (§167): body `{mode, drop_t1}`; mode default `adaptive`, drop_t1 default false.
pub(super) async fn patch_screen_svc(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenSvcPatch>(body)?;
    let mode =
        tetherly_core::ScreenSvcMode::parse_mode(patch.mode.as_deref().unwrap_or("adaptive"));
    match node
        .screen_set_svc_mode(mode, patch.drop_t1.unwrap_or(false))
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_svc_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /screen/svc` (§167): reset SVC layering.
pub(super) async fn delete_screen_svc(node: &Node) -> Handled {
    match node.screen_reset_svc_mode().await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_svc_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /screen/svc/drop-t1` (§167): body `{drop_t1}` default true.
pub(super) async fn post_screen_svc_drop_t1(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<ScreenSvcDropT1Request>(body)?;
    match node
        .screen_set_svc_drop_t1(req.drop_t1.unwrap_or(true))
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_svc_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /screen/probe` (§167): body `{mode, target_bps, trigger}`; absent → report.
pub(super) async fn patch_screen_probe(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenProbePatch>(body)?;
    if let Some(mode_s) = patch.mode {
        let mode = parse_screen_mode::<tetherly_core::ScreenProbeMode>(&mode_s, "probe")?;
        node.screen_set_probe_mode(mode);
    }
    if patch.trigger == Some(true) || patch.target_bps.is_some() {
        let rep = node
            .trigger_screen_probe(patch.target_bps)
            .await
            .map_err(core_error)?;
        return Ok(json(200, &crate::apiv1::model::screen_probe_of(rep)));
    }
    Ok(json(
        200,
        &crate::apiv1::model::screen_probe_of(node.screen_probe_report()),
    ))
}

/// `POST /screen/probe/trigger` (§167): body `{target_bps}` optional.
pub(super) async fn post_screen_probe_trigger(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenProbePatch>(body)?;
    match node.trigger_screen_probe(patch.target_bps).await {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_probe_of(rep))),
        Err(e) => Err(core_error(e)),
    }
}

// -- quality scalar setters --

/// `PATCH /screen/bitrate` (§167): body `{kbps}` or `{bps}`; required.
pub(super) async fn patch_screen_bitrate(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenBitratePatch>(body)?;
    let kbps = match (patch.kbps, patch.bps) {
        (Some(k), _) => Some(k),
        (None, Some(bps)) => Some(bps / 1000),
        (None, None) => None,
    };
    let Some(kbps) = kbps.filter(|k| *k > 0) else {
        return Err(error(
            ErrorCode::BadRequest,
            "missing bitrate parameter (kbps or bps)",
        ));
    };
    let rep = node.screen_set_bitrate_reported(kbps);
    Ok(json(200, &crate::apiv1::model::screen_bitrate_of(rep)))
}

/// `PATCH /screen/fps` (§167): body `{fps}`; required.
pub(super) async fn patch_screen_fps(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenFpsPatch>(body)?;
    let Some(fps) = patch.fps else {
        return Err(error(ErrorCode::BadRequest, "missing fps parameter"));
    };
    let rep = node.screen_set_fps_reported(fps);
    Ok(json(200, &crate::apiv1::model::screen_fps_of(rep)))
}

/// `PATCH /screen/scale` (§167): body `{scale_pct}`; required.
pub(super) async fn patch_screen_scale(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenScalePatch>(body)?;
    let Some(scale_pct) = patch.scale_pct else {
        return Err(error(
            ErrorCode::BadRequest,
            "missing scale parameter (scale_pct)",
        ));
    };
    let rep = node.screen_set_scale_reported(scale_pct);
    Ok(json(200, &crate::apiv1::model::screen_scale_of(rep)))
}

/// `PATCH /screen/profile` (§167): body `{profile, min_qp, max_qp, qp}`; absent → report.
pub(super) async fn patch_screen_profile(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<ScreenProfilePatch>(body)?;
    if let Some(p) = patch.profile.as_deref() {
        let profile =
            parse_screen_mode::<tetherly_core::ScreenContentProfile>(p, "content profile")?;
        node.screen_set_profile_reported(profile);
    }
    if let Some(qp) = patch.qp {
        node.screen_set_qp_range_reported(qp, qp);
    } else if patch.min_qp.is_some() || patch.max_qp.is_some() {
        let cur = node.screen_qp_range();
        let min = patch.min_qp.unwrap_or(cur.0);
        let max = patch.max_qp.unwrap_or(cur.1);
        node.screen_set_qp_range_reported(min, max);
    }
    let rep = node.screen_profile_report();
    Ok(json(200, &crate::apiv1::model::screen_profile_of(rep)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    #[tokio::test]
    async fn snapshot_permit_lives_until_blocking_job_finishes_after_cancellation() {
        let semaphore = Arc::new(Semaphore::new(1));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(run_blocking_snapshot_with_semaphore(
            semaphore.clone(),
            move || {
                started_tx.send(()).unwrap();
                release_rx.blocking_recv().unwrap();
                Ok::<(), CoreError>(())
            },
        ));

        tokio::time::timeout(std::time::Duration::from_secs(1), started_rx)
            .await
            .expect("blocking snapshot should start")
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let available_permits = semaphore.available_permits();
        release_tx.send(()).unwrap();
        let permit =
            tokio::time::timeout(std::time::Duration::from_secs(1), semaphore.acquire_owned())
                .await
                .expect("permit should return after the blocking job finishes")
                .unwrap();
        drop(permit);
        assert_eq!(available_permits, 0);
    }
}
