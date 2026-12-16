// SPDX-License-Identifier: Apache-2.0 OR MIT
//! `/api/v1` facade (ADR-139): typed DTOs from `tetherly-api`, one error
//! envelope, version headers on every response. Auth tiers are enforced in
//! `handle()` before this runs.

pub(super) use super::{write_http_response, UiResponse};
pub(super) use crate::apiv1::hub::EventHub;
pub(super) use crate::apiv1::journal::Frame;
pub(super) use crate::apiv1::model::system;
pub(super) use crate::Node;
pub(super) use serde::de::DeserializeOwned;
pub(super) use serde::Serialize;
pub(super) use std::sync::Arc;
pub(super) use tetherly_api::{
    ActionPolicyPatch,
    ActionTriggerRequest,
    AncsAllowRequest,
    AncsRemoveRequest,
    AudioAttachRequest,
    AudioDetachRequest,
    AudioPolicyPatch,
    BatteryPolicyPatch,
    BatteryStatePatch,
    BenchPolicyPatch,
    BenchStartRequest,
    BlockRequest,
    CameraAttachRequest,
    CameraDetachRequest,
    CameraPolicyPatch,
    CapsUpdate,
    ConnectRequest,
    DevicePatch,
    Diagnostics,
    DialReport,
    DialRequest,
    DisplayAttachRequest,
    DisplayDetachRequest,
    DisplayPolicyPatch,
    ErrorBody,
    ErrorCode,
    Event,
    FocusPolicyPatch,
    FocusSetRequest,
    GestureMapPatch,
    HandoffInboxActionRequest,
    HandoffPolicyPatch,
    HandoffSendRequest,
    Health,
    HeartbeatPatch,
    HotkeysConfigPatch,
    HotkeysSuspendRequest,
    InputAttachRequest,
    InputJumpRequest,
    InputLockRequest,
    InputPolicyPatch,
    InputReleaseRequest,
    InputStartRequest,
    LinkProbeRequest,
    LocalActionRequest,
    LocatePolicyPatch,
    LocateRingRequest,
    LocateStopRequest,
    LogLevel,
    LogLevelRequest,
    LogTail,
    MediaCommandRequest,
    MediaPolicyPatch,
    MediaStatePatch,
    MicAttachRequest,
    MicDetachRequest,
    MicPolicyPatch,
    Patch,
    PeerProfileDto,
    PeerProfilePatch,
    PeerProfileUpdated,
    PinGrant,
    RelayConfigPatch,
    RemoteActionRefreshRequest,
    RemoteSessionAudioPatch,
    RemoteSessionInputReport,
    RemoteSessionInputRequest,
    RemoteSessionPresetRequest,
    RemoteSessionStartRequest,
    RemoteSessionStopRequest,
    ScreenAnnotationAdded,
    ScreenAnnotationCreateRequest,
    ScreenAnnotations,
    ScreenAuthorRequest,
    ScreenBitratePatch,
    ScreenColorPatch,
    ScreenCursorPatch,
    ScreenDeltaPatch,
    ScreenFecPatch,
    ScreenFocusPatch,
    ScreenFpsPatch,
    ScreenHarqPatch,
    ScreenLaserPatch,
    ScreenLaserReport,
    ScreenLatencyPatch,
    ScreenLtrPatch,
    ScreenMatrixModePatch,
    ScreenMotionPatch,
    ScreenPacerPatch,
    ScreenPirPatch,
    ScreenPlaybackStartRequest,
    ScreenPlayoutPatch,
    ScreenPrivacyPatch,
    ScreenProbePatch,
    ScreenProfilePatch,
    ScreenQoePatch,
    ScreenQualityMetricPatch,
    ScreenRecordingSnapshotRequest,
    ScreenRecordingStartRequest,
    ScreenRoiPatch,
    ScreenScalePatch,
    ScreenSnapshotRequest,
    ScreenSquelchPatch,
    // §167: screen domain contract types.
    ScreenStartRequest,
    ScreenSvcDropT1Request,
    ScreenSvcPatch,
    ScreenSwitchRequest,
    ScreenSyncPatch,
    ScreenTileBatchPatch,
    ScreenTileCachePatch,
    ScreenTileLodPatch,
    ScreenTileMotionPatch,
    ScreenTileNackPatch,
    ScreenTilePalettePatch,
    ScreenTilePatch,
    ScreenTilePredictPatch,
    ScreenTilePresentPatch,
    ScreenTileSaliencyPatch,
    ScreenTrendlinePatch,
    ScreenTuningPatch,
    ScreenTwccPatch,
    ScreenWatermarkEnableRequest,
    ScreenWatermarkPatch,
    ScreenWhiteboardExportReport,
    ScreenWhiteboardExportRequest,
    ScreenWhiteboardImportReport,
    ScreenWhiteboardImportRequest,
    ScreenWhiteboardPolicyPatch,
    ScreenWhiteboardPolicyView,
    ScreenWhiteboardRedoReport,
    ScreenWhiteboardUndoReport,
    SettingsPatch,
    SysHost,
    SysProcess,
    SysTelemetry,
    Topic,
    API_VERSION,
};
pub(super) use tetherly_core::CoreError;
pub(super) use tokio::io::AsyncWriteExt;
pub(super) use tokio::net::TcpStream;
pub(super) use tokio::sync::broadcast::error::RecvError;

/// Stamp the contract and daemon version on a v1 response.
pub(super) fn versioned(resp: UiResponse) -> UiResponse {
    resp.with_header(tetherly_api::API_HEADER, API_VERSION.to_string())
        .with_header(tetherly_api::VERSION_HEADER, env!("CARGO_PKG_VERSION"))
}

pub(super) fn json<T: Serialize>(code: u16, v: &T) -> UiResponse {
    match serde_json::to_vec(v) {
        Ok(b) => versioned(UiResponse::new(code, "application/json; charset=utf-8", b)),
        Err(e) => error(ErrorCode::Internal, format!("encode: {e}")),
    }
}

/// A v1 error response: `{"error":{"code","message"}}` with the code's status.
pub(super) fn error(code: ErrorCode, message: impl Into<String>) -> UiResponse {
    let body = serde_json::to_vec(&ErrorBody::new(code, message)).unwrap_or_default();
    versioned(UiResponse::new(
        code.http_status(),
        "application/json; charset=utf-8",
        body,
    ))
}

/// `/api/v1/devices/{id}` -> `id` (one non-empty segment, percent-decoded).
pub(super) fn device_item(path: &str) -> Option<String> {
    Some(super::util::percent_decode(
        path.strip_prefix("/api/v1/devices/")?,
    ))
    .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// `/api/v1/profiles/{id}` -> `id` (one non-empty segment, percent-decoded).
pub(super) fn profile_item(path: &str) -> Option<String> {
    Some(super::util::percent_decode(
        path.strip_prefix("/api/v1/profiles/")?,
    ))
    .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// `/api/v1/devices/{id}/{action}` -> (`id`, `action`); id percent-decoded.
pub(super) fn device_action(path: &str) -> Option<(String, &str)> {
    let rest = path.strip_prefix("/api/v1/devices/")?;
    let (id, action) = rest.split_once('/')?;
    (!id.is_empty() && !action.contains('/')).then_some((super::util::percent_decode(id), action))
}

/// `/api/v1/transfers/{id}/{action}` -> (`id`, `action`).
pub(super) fn transfer_action(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/api/v1/transfers/")?;
    let (id, action) = rest.split_once('/')?;
    (!id.is_empty() && !action.contains('/')).then_some((id, action))
}

/// `/api/v1/inbox/{name}` -> name (single segment, may contain dots;
/// percent-decoded).
pub(super) fn inbox_item(path: &str) -> Option<String> {
    Some(super::util::percent_decode(
        path.strip_prefix("/api/v1/inbox/")?,
    ))
    .filter(|n| !n.is_empty() && !n.contains('/'))
}

/// `/api/v1/inbox/{name}/open` -> name (percent-decoded).
pub(super) fn inbox_open_action(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/v1/inbox/")?;
    let (name, action) = rest.split_once('/')?;
    (action == "open" && !name.is_empty()).then(|| super::util::percent_decode(name))
}

/// §162b: `/api/v1/outbox/{id}/resend` -> id (percent-decoded, single segment).
pub(super) fn outbox_resend_action(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/v1/outbox/")?;
    let (id, action) = rest.split_once('/')?;
    (action == "resend" && !id.is_empty()).then(|| super::util::percent_decode(id))
}

/// v0.2.89: `/api/v1/shelf/{id}` -> id (single segment).
pub(super) fn shelf_item(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/v1/shelf/")?;
    (!rest.is_empty() && !rest.contains('/')).then(|| super::util::percent_decode(rest))
}

/// v0.2.89: `/api/v1/shelf/{owner}/{id}/fetch` -> (owner, id).
pub(super) fn shelf_fetch_action(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix("/api/v1/shelf/")?;
    let mut it = rest.split('/');
    let (owner, id, action) = (it.next()?, it.next()?, it.next()?);
    (it.next().is_none() && action == "fetch" && !owner.is_empty() && !id.is_empty()).then(|| {
        (
            super::util::percent_decode(owner),
            super::util::percent_decode(id),
        )
    })
}

/// §164: `/api/v1/action/local/{id}` -> id (percent-decoded) — the
/// remove-local-action route (legacy `DELETE /api/action/local?id=`).
pub(super) fn action_local_item(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/v1/action/local/")?;
    (!rest.is_empty() && !rest.contains('/')).then(|| super::util::percent_decode(rest))
}

/// §162b: `/api/v1/inbox/{name}/content` -> name (percent-decoded) — the raw
/// file-bytes download route (legacy `/api/file/inbox/download`).
pub(super) fn inbox_content_item(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/v1/inbox/")?;
    let (name, action) = rest.split_once('/')?;
    (action == "content" && !name.is_empty()).then(|| super::util::percent_decode(name))
}

/// Methods each known v1 path answers; drives 404 vs 405.
pub(super) fn allowed(path: &str) -> Option<&'static [&'static str]> {
    match path {
        "/api/v1/health"
        | "/api/v1/system"
        | "/api/v1/events"
        | "/api/v1/devices"
        | "/api/v1/pairing"
        | "/api/v1/layout"
        | "/api/v1/activity"
        | "/api/v1/diagnostics"
        | "/api/v1/diagnostics/sys"
        | "/api/v1/diagnostics/logs"
        | "/api/v1/doctor" => Some(&["GET"]),
        "/api/v1/link" => Some(&["GET"]),
        "/api/v1/link/heartbeat" => Some(&["GET", "PATCH"]),
        "/api/v1/transfers" => Some(&["GET", "POST", "DELETE"]),
        "/api/v1/transfers/client" => Some(&["POST"]),
        "/api/v1/inbox" => Some(&["GET", "DELETE", "POST"]),
        p if inbox_content_item(p).is_some() => Some(&["GET"]),
        "/api/v1/settings" => Some(&["GET", "PATCH"]),
        "/api/v1/pairing/pin" => Some(&["GET", "DELETE"]),
        "/api/v1/pairing/pin/rotate" | "/api/v1/input/release" => Some(&["POST"]),
        "/api/v1/pairing/dial" => Some(&["POST"]),
        "/api/v1/diagnostics/log-level" => Some(&["PATCH"]),
        "/api/v1/diagnostics/metrics" => Some(&["GET", "PATCH"]),
        "/api/v1/profiles" => Some(&["GET"]),
        "/api/v1/caps" => Some(&["GET", "PATCH"]),
        "/api/v1/caps/peers" => Some(&["GET"]),
        "/api/v1/topology" => Some(&["GET"]),
        "/api/v1/topology/layout" => Some(&["PUT"]),
        "/api/v1/topology/peers" => Some(&["GET"]),
        "/api/v1/topology/policy" => Some(&["GET", "PATCH"]),
        "/api/v1/topology/links" => Some(&["POST"]),
        "/api/v1/topology/unlinks" => Some(&["POST"]),
        "/api/v1/topology/sync" => Some(&["POST"]),
        "/api/v1/topology/config" => Some(&["PATCH"]),
        "/api/v1/routes" => Some(&["GET", "POST", "DELETE"]),
        "/api/v1/net" => Some(&["GET"]),
        "/api/v1/net/refresh" => Some(&["POST"]),
        "/api/v1/relay" => Some(&["GET", "PATCH"]),
        "/api/v1/airplay" => Some(&["GET"]),
        "/api/v1/airplay/start" | "/api/v1/airplay/stop" => Some(&["POST"]),
        // §160: discovery + daemon lifecycle (restart/shutdown are the
        // pre-classified Admin routes the tier table reserved).
        "/api/v1/discovery" => Some(&["GET", "POST"]),
        "/api/v1/system/restart" | "/api/v1/system/shutdown" => Some(&["POST"]),
        "/api/v1/system/update" => Some(&["GET", "PATCH"]),
        "/api/v1/system/update/check" | "/api/v1/system/update/apply" => Some(&["POST"]),
        // §161: notify / reply / OTP + peer message domains.
        "/api/v1/notify" => Some(&["POST"]),
        "/api/v1/notify/candidates" | "/api/v1/notify/replies" => Some(&["GET"]),
        "/api/v1/notify/config" => Some(&["GET", "PATCH"]),
        "/api/v1/notify/dismissals" => Some(&["POST"]),
        "/api/v1/notify/otp" | "/api/v1/notify/open" | "/api/v1/notify/test" => Some(&["POST"]),
        "/api/v1/notify/copies" | "/api/v1/notify/insertions" => Some(&["POST"]),
        "/api/v1/replies" | "/api/v1/replies/take" => Some(&["POST"]),
        "/api/v1/messages" => Some(&["GET", "POST", "DELETE"]),
        // §162b: file domain — offers/decisions, outbox, storage, resume,
        // auto-accept policy (transfers/inbox gate above).
        "/api/v1/offers" => Some(&["GET"]),
        "/api/v1/offers/accept" | "/api/v1/offers/reject" => Some(&["POST"]),
        "/api/v1/transfers/multi" | "/api/v1/transfers/batch" => Some(&["POST"]),
        "/api/v1/outbox" => Some(&["GET", "DELETE"]),
        p if outbox_resend_action(p).is_some() => Some(&["POST"]),
        // v0.2.89: shared shelf + Windows drag probe callback.
        "/api/v1/shelf" => Some(&["GET", "POST"]),
        p if shelf_item(p).is_some() => Some(&["DELETE"]),
        p if shelf_fetch_action(p).is_some() => Some(&["POST"]),
        "/api/v1/drag/probe" => Some(&["POST"]),
        "/api/v1/drag/native/poll" | "/api/v1/drag/native/result" => Some(&["POST"]),
        "/api/v1/storage" => Some(&["GET"]),
        "/api/v1/storage/clean" => Some(&["POST"]),
        "/api/v1/resume" => Some(&["GET"]),
        "/api/v1/policy/auto-accept" => Some(&["GET", "PATCH"]),
        // §163: clipboard sync + audit trail domains.
        "/api/v1/clip" => Some(&["GET", "DELETE"]),
        "/api/v1/clip/status" | "/api/v1/clip/history" => Some(&["GET"]),
        "/api/v1/clip/sync" | "/api/v1/clip/poll" => Some(&["POST"]),
        "/api/v1/clip/policy" => Some(&["GET", "PATCH"]),
        "/api/v1/audit" => Some(&["GET", "DELETE"]),
        // §164: remote action + link benchmark domains.
        "/api/v1/action/local" => Some(&["GET", "POST"]),
        p if action_local_item(p).is_some() => Some(&["DELETE"]),
        "/api/v1/action/remote" => Some(&["GET"]),
        "/api/v1/action/remote/refresh" | "/api/v1/action/trigger" => Some(&["POST"]),
        "/api/v1/action/history" => Some(&["GET"]),
        "/api/v1/action/policy" => Some(&["GET", "PATCH"]),
        "/api/v1/bench" => Some(&["GET"]),
        "/api/v1/bench/start" | "/api/v1/bench/stop" => Some(&["POST"]),
        "/api/v1/bench/policy" => Some(&["GET", "PATCH"]),
        "/api/v1/recommendation" => Some(&["GET"]),
        // §165: battery/power domain.
        "/api/v1/battery/state" => Some(&["GET", "PATCH"]),
        "/api/v1/battery/policy" => Some(&["GET", "PATCH"]),
        // §165: media control domain.
        "/api/v1/media/command" | "/api/v1/media/state/sync" => Some(&["POST", "PATCH"]),
        "/api/v1/media/state" => Some(&["GET", "PATCH"]),
        "/api/v1/media/policy" => Some(&["GET", "PATCH"]),
        // §165: ANCS (iPhone notification bridge) domain.
        "/api/v1/ancs" => Some(&["GET"]),
        "/api/v1/ancs/connect" | "/api/v1/ancs/disconnect" => Some(&["POST"]),
        "/api/v1/ancs/allow" => Some(&["POST", "DELETE"]),
        "/api/v1/ancs/rules/clear" => Some(&["POST"]),
        // §165: input tunnel domain.
        "/api/v1/input" => Some(&["GET"]),
        "/api/v1/input/trace" => Some(&["GET"]),
        "/api/v1/input/start" | "/api/v1/input/stop" => Some(&["POST"]),
        "/api/v1/input/tunnel" => Some(&["GET"]),
        "/api/v1/input/tunnel/attach" | "/api/v1/input/tunnel/release" => Some(&["POST"]),
        "/api/v1/input/policy" => Some(&["GET", "PATCH"]),
        "/api/v1/input/gesture" => Some(&["GET", "PATCH"]),
        "/api/v1/input/lock" => Some(&["GET", "POST"]),
        "/api/v1/input/jump" => Some(&["POST"]),
        "/api/v1/input/hotkeys" => Some(&["GET", "PATCH"]),
        "/api/v1/input/hotkeys/suspend" => Some(&["POST"]),
        // ADR-138: embedded remote desktop session & control domain.
        "/api/v1/remote/session" => Some(&["GET"]),
        "/api/v1/remote/session/start"
        | "/api/v1/remote/session/stop"
        | "/api/v1/remote/session/input" => Some(&["POST"]),
        "/api/v1/remote/session/preset" => Some(&["PATCH"]),
        "/api/v1/remote/session/audio" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/frame" | "/api/v1/screen/frame/h264" => Some(&["GET"]),
        // §165: handoff (URL/resource inbox) domain.
        "/api/v1/handoff" | "/api/v1/handoff/inbox" => Some(&["GET", "DELETE"]),
        "/api/v1/handoff/send" | "/api/v1/handoff/send/multi" => Some(&["POST"]),
        "/api/v1/handoff/inbox/open" | "/api/v1/handoff/inbox/dismiss" => Some(&["POST"]),
        "/api/v1/handoff/policy" => Some(&["GET", "PATCH"]),
        // §165: focus (DND / quiet hours) domain.
        "/api/v1/focus/state" => Some(&["GET", "POST"]),
        "/api/v1/focus/peers" => Some(&["GET"]),
        "/api/v1/focus/sync" => Some(&["POST"]),
        "/api/v1/focus/policy" => Some(&["GET", "PATCH"]),
        // §165: camera (virtual camera streaming) domain.
        "/api/v1/camera" => Some(&["GET"]),
        "/api/v1/camera/attach" | "/api/v1/camera/detach" => Some(&["POST"]),
        "/api/v1/camera/policy" => Some(&["GET", "PATCH"]),
        // §165: mic (virtual microphone / intercom) domain.
        "/api/v1/mic" => Some(&["GET"]),
        "/api/v1/mic/attach" | "/api/v1/mic/detach" => Some(&["POST"]),
        "/api/v1/mic/policy" => Some(&["GET", "PATCH"]),
        // §165: audio routing domain.
        "/api/v1/audio" => Some(&["GET"]),
        "/api/v1/audio/attach" | "/api/v1/audio/detach" => Some(&["POST"]),
        "/api/v1/audio/policy" => Some(&["GET", "PATCH"]),
        // §165: locate (find-my ringing) domain.
        "/api/v1/locate/status" => Some(&["GET"]),
        "/api/v1/locate/ring" | "/api/v1/locate/stop" => Some(&["POST"]),
        "/api/v1/locate/policy" => Some(&["GET", "PATCH"]),
        // §165: virtual display domain.
        "/api/v1/display/virtual" => Some(&["GET"]),
        "/api/v1/display/virtual/attach" | "/api/v1/display/virtual/detach" => Some(&["POST"]),
        "/api/v1/display/virtual/policy" => Some(&["GET", "PATCH"]),
        // §167: screen streaming domain.
        "/api/v1/screen" => Some(&["GET"]),
        "/api/v1/screen/allow"
        | "/api/v1/screen/revoke"
        | "/api/v1/screen/start"
        | "/api/v1/screen/stop"
        | "/api/v1/screen/keyframe" => Some(&["POST"]),
        "/api/v1/screen/displays" => Some(&["GET"]),
        "/api/v1/screen/switch" => Some(&["POST"]),
        "/api/v1/screen/privacy" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/recording" => Some(&["GET"]),
        "/api/v1/screen/recording/start" | "/api/v1/screen/recording/stop" => Some(&["POST"]),
        "/api/v1/screen/recording/replay" => Some(&["GET"]),
        "/api/v1/screen/recording/snapshot" => Some(&["GET", "POST"]),
        "/api/v1/screen/playback" => Some(&["GET"]),
        "/api/v1/screen/playback/start"
        | "/api/v1/screen/playback/pause"
        | "/api/v1/screen/playback/resume"
        | "/api/v1/screen/playback/stop" => Some(&["POST"]),
        "/api/v1/screen/snapshot" => Some(&["GET", "POST"]),
        "/api/v1/screen/laser" => Some(&["GET", "POST"]),
        "/api/v1/screen/annotation" => Some(&["GET", "POST", "DELETE"]),
        "/api/v1/screen/whiteboard/undo"
        | "/api/v1/screen/whiteboard/redo"
        | "/api/v1/screen/whiteboard/clear"
        | "/api/v1/screen/whiteboard/import" => Some(&["POST"]),
        "/api/v1/screen/whiteboard/export" => Some(&["GET", "POST"]),
        "/api/v1/screen/whiteboard/policy" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/watermark" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/watermark/enable" | "/api/v1/screen/watermark/disable" => Some(&["POST"]),
        "/api/v1/screen/probe/trigger"
        | "/api/v1/screen/sync/trigger"
        | "/api/v1/screen/svc/drop-t1"
        | "/api/v1/screen/ltr/anchor"
        | "/api/v1/screen/ltr/recover" => Some(&["POST"]),
        "/api/v1/screen/cursor" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/trendline" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/squelch" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/fec" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/pacer" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/harq" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/twcc" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/sync" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/latency" => Some(&["GET", "PATCH", "DELETE"]),
        "/api/v1/screen/tuning" => Some(&["GET", "PATCH", "DELETE"]),
        "/api/v1/screen/playout" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/matrix" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/bitrate"
        | "/api/v1/screen/fps"
        | "/api/v1/screen/scale"
        | "/api/v1/screen/profile" => Some(&["GET", "PATCH"]),
        "/api/v1/screen/color"
        | "/api/v1/screen/delta"
        | "/api/v1/screen/metric"
        | "/api/v1/screen/qoe"
        | "/api/v1/screen/pir"
        | "/api/v1/screen/motion"
        | "/api/v1/screen/roi" => Some(&["GET", "PATCH", "DELETE"]),
        "/api/v1/screen/focus" => Some(&["GET", "PATCH", "DELETE"]),
        "/api/v1/screen/tile"
        | "/api/v1/screen/tile/cache"
        | "/api/v1/screen/tile/palette"
        | "/api/v1/screen/tile/predict"
        | "/api/v1/screen/tile/present"
        | "/api/v1/screen/tile/nack"
        | "/api/v1/screen/tile/saliency"
        | "/api/v1/screen/tile/lod"
        | "/api/v1/screen/tile/batch"
        | "/api/v1/screen/tile/motion" => Some(&["GET", "PATCH", "DELETE"]),
        "/api/v1/screen/ltr" => Some(&["GET", "PATCH", "DELETE"]),
        "/api/v1/screen/svc" => Some(&["GET", "PATCH", "DELETE"]),
        "/api/v1/screen/probe" => Some(&["GET", "PATCH"]),

        p if profile_item(p).is_some() => Some(&["GET", "PATCH"]),
        p if matches!(device_action(p), Some((_, "caps"))) => Some(&["GET"]),
        p if device_item(p).is_some() => Some(&["GET", "PATCH", "DELETE"]),
        p => match device_action(p) {
            Some((_, "connect"))
            | Some((_, "disconnect"))
            | Some((_, "probe"))
            | Some((_, "ping")) => Some(&["POST"]),
            Some((_, "block")) => Some(&["POST", "DELETE"]),
            _ => match transfer_action(p) {
                Some((_, "cancel")) => Some(&["POST"]),
                _ => match inbox_open_action(p) {
                    Some(_) => Some(&["POST"]),
                    None => match inbox_item(p) {
                        Some(_) => Some(&["DELETE"]),
                        None => None,
                    },
                },
            },
        },
    }
}

pub(super) fn no_content() -> UiResponse {
    versioned(UiResponse::new(
        204,
        "application/json; charset=utf-8",
        Vec::new(),
    ))
}

/// Strict JSON body for non-Default DTOs (all fields required).
pub(super) fn parse_body_strict<T: DeserializeOwned>(body: &[u8]) -> Result<T, UiResponse> {
    serde_json::from_slice(body)
        .map_err(|e| error(ErrorCode::BadRequest, format!("invalid body: {e}")))
}

/// Strict JSON body; an empty body reads as `{}`.
pub(super) fn parse_body<T: DeserializeOwned + Default>(body: &[u8]) -> Result<T, UiResponse> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(body)
        .map_err(|e| error(ErrorCode::BadRequest, format!("invalid body: {e}")))
}

/// Map a node error onto the v1 envelope. Every variant the daemon can
/// surface to a v1 route gets its legacy-mirrored class; the catch-all
/// stays `Internal` so a genuinely unexpected fault is not masked as a
/// client problem.
pub(super) fn core_error(e: CoreError) -> UiResponse {
    use CoreError as E;
    let code = match &e {
        E::PeerNotFound(_) | E::UnknownCandidate | E::UnknownTransfer => ErrorCode::NotFound,
        // Inbox lookups surface missing files as File("file not found…");
        // legacy /api/file/inbox maps the same shape to 404.
        E::File(ref msg) if msg.contains("not found") => ErrorCode::NotFound,
        E::InvalidAlias(_)
        | E::InvalidProfile(_)
        | E::InvalidRoute(_)
        | E::InvalidPayload(_)
        | E::InvalidConfig(_)
        | E::InvalidDeviceId
        | E::InvalidPin
        | E::InvalidPublicKey
        | E::UnsafeFileName
        | E::EmptyReply
        | E::ResumeOffset
        | E::InsertRefused(_)
        | E::OpenRefused(_)
        | E::FileNotAccepted
        | E::FileAlreadyDecided
        | E::InputFrame
        | E::InputSeqJump
        | E::InputRequiresTrust
        | E::AncsFrame
        | E::ScreenFrame
        | E::ScreenSeqJump
        | E::ScreenTooLarge
        | E::ScreenFragment => ErrorCode::BadRequest,
        // Caller-side state: the request is valid but cannot run now.
        E::NoConnectedPeer
        | E::PingTimeout
        | E::PeerBlocked(_)
        | E::StaticKeyChanged
        | E::Revoked => ErrorCode::Conflict,
        E::FileTooLarge(_) | E::PayloadTooLarge | E::HelloTooLarge | E::ClipboardTooLarge => {
            ErrorCode::PayloadTooLarge
        }
        E::NoTargetsMatched(_) | E::NoAncsTransport | E::NoOtp | E::ScreenRefused(_) => {
            ErrorCode::Unavailable
        }
        _ => ErrorCode::Internal,
    };
    error(code, e.to_string())
}

/// Resolve a path id (id, alias or unique prefix) to the canonical id.
pub(super) fn resolve(node: &Node, id: &str) -> Result<String, UiResponse> {
    node.resolve_peer(id)
        .map(|d| d.to_string())
        .map_err(core_error)
}

pub(super) fn device_json(node: &Node, id: &str) -> UiResponse {
    match crate::apiv1::model::device(node, id) {
        Some(d) => json(200, &d),
        None => error(ErrorCode::NotFound, format!("no such device: {id}")),
    }
}

pub(super) async fn route(
    method: &str,
    path: &str,
    query: Option<&str>,
    body: &[u8],
    node: &Node,
    hub: &Arc<EventHub>,
    granted: Option<crate::apitoken::Tier>,
) -> UiResponse {
    let include_screen_paths = granted >= Some(crate::apitoken::Tier::Admin);
    let result = match (method, path) {
        ("GET", "/api/v1/health") => Ok(json(200, &Health::new(env!("CARGO_PKG_VERSION")))),
        ("GET", "/api/v1/system") => Ok(json(200, &system(node))),
        ("GET", "/api/v1/devices") => Ok(json(200, &crate::apiv1::model::devices(node))),
        ("GET", "/api/v1/pairing") => Ok(json(200, &crate::apiv1::model::pairing(node))),
        ("GET", "/api/v1/pairing/pin") => Ok(get_pin(node)),
        ("POST", "/api/v1/pairing/pin/rotate") => rotate_pin(node),
        ("POST", "/api/v1/pairing/dial") => dial_peer(node, body).await,
        ("DELETE", "/api/v1/pairing/pin") => {
            node.clear_pin();
            Ok(no_content())
        }
        ("GET", "/api/v1/transfers") => Ok(json(200, &crate::apiv1::model::transfers(node))),
        ("GET", "/api/v1/inbox") => {
            // §162a: optional `search`/`limit` mirror the legacy inbox list
            // query (substring match, capped listing).
            let search = profile_filter(query, "search");
            let limit = match profile_filter(query, "limit") {
                Some(raw) => match raw.parse::<usize>() {
                    Ok(n) => Some(n),
                    Err(_) => {
                        return error(ErrorCode::BadRequest, format!("invalid limit value: {raw}"));
                    }
                },
                None => None,
            };
            Ok(json(
                200,
                &crate::apiv1::model::inbox(node, search.as_deref(), limit),
            ))
        }
        ("GET", "/api/v1/layout") => Ok(json(200, &crate::apiv1::model::layout(node))),
        ("GET", "/api/v1/settings") => Ok(json(200, &crate::apiv1::model::settings(node))),
        ("GET", "/api/v1/relay") => Ok(get_relay(node)),
        ("PATCH", "/api/v1/relay") => patch_relay(node, body),
        ("GET", "/api/v1/airplay") => Ok(json(200, &node.airplay_status_v1())),
        ("POST", "/api/v1/airplay/start") => {
            match parse_body::<tetherly_api::AirPlayStartRequest>(body) {
                Ok(req) => {
                    let has_custom_bin = req
                        .binary_path
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    if has_custom_bin && granted < Some(crate::apitoken::Tier::Admin) {
                        Err(error(
                            ErrorCode::Forbidden,
                            "custom AirPlay binary_path requires Admin token",
                        ))
                    } else {
                        node.airplay_start_v1(req.service_name, req.binary_path)
                            .await
                            .map(|s| json(200, &s))
                            .map_err(core_error)
                    }
                }
                Err(e) => Err(e),
            }
        }
        ("POST", "/api/v1/airplay/stop") => Ok(json(200, &node.airplay_stop_v1().await)),
        ("GET", "/api/v1/link") => Ok(json(200, &crate::apiv1::model::link_quality(node))),
        ("GET", "/api/v1/link/heartbeat") => Ok(json(200, &crate::apiv1::model::heartbeat(node))),
        ("PATCH", "/api/v1/link/heartbeat") => patch_heartbeat(node, body),
        ("GET", "/api/v1/activity") => Ok(json(200, &crate::apiv1::model::activity(node))),
        ("POST", "/api/v1/input/release") => match node.input_stop_reported().await {
            Ok(_) => Ok(json(200, &crate::apiv1::model::input(node).await)),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/diagnostics") => Ok(json(
            200,
            &Diagnostics {
                event_seq: hub.current(),
                legacy_routes: hub.legacy.snapshot(),
            },
        )),
        ("GET", "/api/v1/doctor") => Ok(json(200, &crate::apiv1::model::doctor(node))),
        ("GET", "/api/v1/diagnostics/sys") => match node.system_report() {
            Ok(rep) => Ok(json(
                200,
                &SysTelemetry {
                    ok: rep.ok,
                    node_name: rep.node_name,
                    device_id: rep.device_id,
                    process: SysProcess {
                        pid: rep.process.pid,
                        uptime_secs: rep.process.uptime_secs,
                        rss_bytes: rep.process.rss_bytes,
                        virt_bytes: rep.process.virt_bytes,
                        thread_count: rep.process.thread_count,
                        open_fds: rep.process.open_fds,
                        cpu_time_ms: rep.process.cpu_time_ms,
                        memory_rss_formatted: rep.process.memory_rss_formatted,
                        memory_virt_formatted: rep.process.memory_virt_formatted,
                    },
                    host: SysHost {
                        os: rep.host.os,
                        arch: rep.host.arch,
                        num_cpus: rep.host.num_cpus,
                        total_memory_bytes: rep.host.total_memory_bytes,
                        total_memory_formatted: rep.host.total_memory_formatted,
                    },
                    timestamp_ms: rep.timestamp_ms,
                },
            )),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/diagnostics/logs") => log_tail(query).await,
        ("PATCH", "/api/v1/diagnostics/log-level") => log_level(body),
        ("GET", "/api/v1/diagnostics/metrics") => {
            Ok(json(200, &crate::apiv1::model::traffic(node)))
        }
        ("PATCH", "/api/v1/diagnostics/metrics") => {
            node.reset_traffic_metrics();
            Ok(json(200, &crate::apiv1::model::traffic(node)))
        }
        ("PATCH", "/api/v1/settings") => patch_settings(node, body),
        ("DELETE", "/api/v1/transfers") => {
            node.clear_terminal_transfers();
            Ok(json(200, &crate::apiv1::model::transfers(node)))
        }
        ("DELETE", "/api/v1/inbox") => {
            // §162a: optional `before=<unix secs>` mirrors the legacy
            // inbox/clear cutoff — files modified at/after the cutoff stay.
            let before = match profile_filter(query, "before") {
                Some(raw) => match raw.parse::<u64>() {
                    Ok(secs) => Some(secs),
                    Err(_) => {
                        return error(
                            ErrorCode::BadRequest,
                            format!("invalid before value: {raw}"),
                        );
                    }
                },
                None => None,
            };
            match node.clear_inbox(before) {
                Ok(_) => Ok(json(200, &crate::apiv1::model::inbox(node, None, None))),
                Err(e) => Err(core_error(e)),
            }
        }
        ("POST", "/api/v1/inbox") => {
            // §162a: name-less open — reveal the inbox directory itself (the
            // named-file variant lives at POST /inbox/{name}/open).
            open_inbox_dir(node, granted).await
        }
        ("GET", "/api/v1/offers") => {
            // §162b: pending offers resource with the legacy id/peer filters.
            let id = profile_filter(query, "id");
            let peer = profile_filter(query, "peer");
            match crate::apiv1::model::file_offers(node, id.as_deref(), peer.as_deref()) {
                Ok(rep) => Ok(json(200, &rep)),
                Err(e) => Err(core_error(e)),
            }
        }
        ("POST", "/api/v1/offers/accept") => post_file_decision(node, query, body, true).await,
        ("POST", "/api/v1/offers/reject") => post_file_decision(node, query, body, false).await,
        ("POST", "/api/v1/transfers/multi") => post_file_send_multi(node, body).await,
        ("POST", "/api/v1/transfers/batch") => post_file_send_batch(node, body).await,
        ("POST", "/api/v1/transfers/client") => post_client_file_send(node, body).await,
        ("POST", "/api/v1/transfers") => post_file_send(node, body).await,
        ("GET", "/api/v1/outbox") => {
            // §162b: outbox resource with the legacy peer/status/limit query.
            let peer = profile_filter(query, "peer");
            let status = match profile_filter(query, "status") {
                Some(raw) => match raw.parse::<crate::runtime::OutboxStatus>() {
                    Ok(st) => Some(st),
                    Err(e) => {
                        return error(ErrorCode::BadRequest, e);
                    }
                },
                None => None,
            };
            let limit = match profile_filter(query, "limit") {
                Some(raw) => match raw.parse::<usize>() {
                    Ok(n) => Some(n),
                    Err(_) => {
                        return error(ErrorCode::BadRequest, format!("invalid limit value: {raw}"));
                    }
                },
                None => None,
            };
            match crate::apiv1::model::outbox(node, peer.as_deref(), status, limit) {
                Ok(rep) => Ok(json(200, &rep)),
                Err(e) => Err(core_error(e)),
            }
        }
        ("DELETE", "/api/v1/outbox") => {
            // §162b: purge outbox records, optionally scoped to peer/status.
            let peer = profile_filter(query, "peer");
            let status = match profile_filter(query, "status") {
                Some(raw) => match raw.parse::<crate::runtime::OutboxStatus>() {
                    Ok(st) => Some(st),
                    Err(e) => {
                        return error(ErrorCode::BadRequest, e);
                    }
                },
                None => None,
            };
            match node.clear_outbox(peer.as_deref(), status) {
                Ok(rep) => Ok(json(200, &crate::apiv1::model::outbox_clear(rep))),
                Err(e) => Err(core_error(e)),
            }
        }
        ("GET", "/api/v1/shelf") => Ok(json(200, &node.shelf_view())),
        ("POST", "/api/v1/shelf") => post_shelf(node, body).await,
        ("DELETE", p) if shelf_item(p).is_some() => {
            delete_shelf(node, &shelf_item(p).unwrap_or_default()).await
        }
        ("POST", p) if shelf_fetch_action(p).is_some() => {
            let (owner, id) = shelf_fetch_action(p).unwrap_or_default();
            post_shelf_fetch(node, &owner, &id).await
        }
        ("POST", "/api/v1/drag/probe") => post_drag_probe(node, body),
        ("POST", "/api/v1/drag/native/poll") => post_native_drag_poll(node, body),
        ("POST", "/api/v1/drag/native/result") => post_native_drag_result(node, body),
        ("POST", p) if outbox_resend_action(p).is_some() => {
            post_outbox_resend(node, &outbox_resend_action(p).unwrap_or_default()).await
        }
        ("GET", "/api/v1/storage") => {
            let mut rep = crate::apiv1::model::storage(node);
            if granted < Some(crate::apitoken::Tier::Admin) {
                // P3: absolute filesystem layout is Admin-only; lower tiers
                // get stable placeholders instead of the daemon's data dir.
                rep.data_dir = "<data-dir>".to_string();
                rep.inbox_dir = "<data-dir>/inbox".to_string();
            }
            Ok(json(200, &rep))
        }
        ("POST", "/api/v1/storage/clean") => {
            // §162b: `orphaned_only` defaults to true (legacy parity); an
            // explicit false also sweeps in-flight partials.
            let orphaned_only = if body.iter().all(u8::is_ascii_whitespace) {
                true
            } else {
                match serde_json::from_slice::<tetherly_api::StorageCleanBody>(body) {
                    Ok(d) => d.orphaned_only.unwrap_or(true),
                    Err(e) => {
                        return error(ErrorCode::BadRequest, format!("invalid body: {e}"));
                    }
                }
            };
            Ok(json(
                200,
                &crate::apiv1::model::storage_clean(node.clean_storage(orphaned_only)),
            ))
        }
        ("GET", "/api/v1/resume") => Ok(json(200, &crate::apiv1::model::resume_markers(node))),
        ("GET", "/api/v1/policy/auto-accept") => {
            Ok(json(200, &crate::apiv1::model::auto_accept_policy(node)))
        }
        ("PATCH", "/api/v1/policy/auto-accept") => patch_auto_accept_policy(node, body),
        // §163: clipboard sync domain. `GET /clip` is the one plaintext
        // readback; the rest are metadata-only (zero-plaintext rule).
        ("GET", "/api/v1/clip") => Ok(json(200, &crate::apiv1::model::clip_content(node))),
        ("DELETE", "/api/v1/clip") => match crate::apiv1::model::clip_clear(node) {
            Ok(rep) => Ok(json(200, &rep)),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/clip/status") => match crate::apiv1::model::clip_status(node) {
            Ok(rep) => Ok(json(200, &rep)),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/clip/history") => {
            let limit = query.and_then(|q| {
                profile_filter(Some(q), "limit").and_then(|s| s.parse::<usize>().ok())
            });
            Ok(json(200, &crate::apiv1::model::clip_history(node, limit)))
        }
        ("POST", "/api/v1/clip/sync") => post_clip_sync(node, body).await,
        ("POST", "/api/v1/clip/poll") => match node.poll_clipboard_auto_sync().await {
            Ok(count) => Ok(json(
                200,
                &crate::apiv1::model::clip_poll(node, count as u64),
            )),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/clip/policy") => Ok(json(200, &crate::apiv1::model::clip_policy(node))),
        ("PATCH", "/api/v1/clip/policy") => patch_clip_policy(node, query, body).await,
        // §163: audit trail domain (clear reuses the DELETE verb).
        ("GET", "/api/v1/audit") => get_audit_v1(node, query, body),
        ("DELETE", "/api/v1/audit") => Ok(json(200, &crate::apiv1::model::audit_clear(node))),
        // §164: remote action domain.
        ("GET", "/api/v1/action/local") => Ok(json(200, &crate::apiv1::model::local_actions(node))),
        ("POST", "/api/v1/action/local") => post_action_local(node, body).await,
        ("DELETE", p) if action_local_item(p).is_some() => {
            let id = action_local_item(p).unwrap_or_default();
            match crate::apiv1::model::local_action_remove(node, &id) {
                Ok(rep) => Ok(json(200, &rep)),
                Err(e) => Err(core_error(e)),
            }
        }
        ("GET", "/api/v1/action/remote") => {
            match query.and_then(|q| super::parse_query_map(q).get("peer").cloned()) {
                Some(peer) => match crate::apiv1::model::remote_actions(node, &peer) {
                    Ok(rep) => Ok(json(200, &rep)),
                    Err(e) => Err(core_error(e)),
                },
                None => Err(error(ErrorCode::BadRequest, "missing peer")),
            }
        }
        ("POST", "/api/v1/action/remote/refresh") => {
            let req = parse_body::<RemoteActionRefreshRequest>(body);
            let peer = match req
                .ok()
                .and_then(|r| r.peer)
                .or_else(|| query.and_then(|q| super::parse_query_map(q).get("peer").cloned()))
            {
                Some(p) if !p.trim().is_empty() => p,
                _ => return error(ErrorCode::BadRequest, "missing peer"),
            };
            match node.query_remote_actions(&peer).await {
                Ok(rep) => Ok(json(200, &crate::apiv1::model::remote_actions_report(rep))),
                Err(e) => Err(core_error(e)),
            }
        }
        ("POST", "/api/v1/action/trigger") => {
            let req: ActionTriggerRequest = if body.iter().all(u8::is_ascii_whitespace) {
                let q = query.map(super::parse_query_map).unwrap_or_default();
                let action_id = q.get("action_id").cloned().or_else(|| q.get("id").cloned());
                match (q.get("peer").cloned(), action_id) {
                    (Some(peer), Some(action_id)) => ActionTriggerRequest { peer, action_id },
                    _ => return error(ErrorCode::BadRequest, "missing peer/action_id"),
                }
            } else {
                match parse_body_strict::<ActionTriggerRequest>(body) {
                    Ok(r) => r,
                    Err(resp) => return resp,
                }
            };
            match crate::apiv1::model::action_trigger(node, &req.peer, &req.action_id).await {
                Ok(rep) => Ok(json(200, &rep)),
                Err(e) => Err(core_error(e)),
            }
        }
        ("GET", "/api/v1/action/history") => {
            Ok(json(200, &crate::apiv1::model::action_history(node)))
        }
        ("GET", "/api/v1/action/policy") => {
            Ok(json(200, &crate::apiv1::model::action_policy(node)))
        }
        ("PATCH", "/api/v1/action/policy") => patch_action_policy(node, query, body).await,
        // §164: link benchmark + recommendation domain.
        ("GET", "/api/v1/bench") => Ok(json(200, &crate::apiv1::model::bench_status(node))),
        ("POST", "/api/v1/bench/start") => post_bench_start(node, query, body).await,
        ("POST", "/api/v1/bench/stop") => match node.bench_stop().await {
            Ok(rep) => Ok(json(200, &crate::apiv1::model::bench_decision(rep))),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/bench/policy") => Ok(json(200, &crate::apiv1::model::bench_policy(node))),
        ("PATCH", "/api/v1/bench/policy") => patch_bench_policy(node, query, body).await,
        ("GET", "/api/v1/recommendation") => {
            let peer = query.and_then(|q| super::parse_query_map(q).get("peer").cloned());
            match peer {
                Some(p) => match crate::apiv1::model::recommendation(node, &p) {
                    Ok(rep) => Ok(json(200, &rep)),
                    Err(e) => Err(core_error(e)),
                },
                None => Ok(json(200, &crate::apiv1::model::recommendation_status(node))),
            }
        }
        // §165: battery/power domain.
        ("GET", "/api/v1/battery/state") => get_battery_state(node, query).await,
        ("PATCH", "/api/v1/battery/state") => patch_battery_state(node, query, body).await,
        ("GET", "/api/v1/battery/policy") => {
            Ok(json(200, &crate::apiv1::model::battery_policy(node)))
        }
        ("PATCH", "/api/v1/battery/policy") => patch_battery_policy(node, query, body).await,
        // §165: media control domain.
        ("POST", "/api/v1/media/command") => post_media_command(node, query, body).await,
        ("GET", "/api/v1/media/state") => get_media_state(node, query),
        ("PATCH", "/api/v1/media/state") => patch_media_state(node, body),
        ("GET", "/api/v1/media/policy") => Ok(json(200, &crate::apiv1::model::media_policy(node))),
        ("PATCH", "/api/v1/media/policy") => patch_media_policy(node, query, body).await,
        // §165: ANCS (iPhone notification bridge) domain.
        ("GET", "/api/v1/ancs") => Ok(json(200, &crate::apiv1::model::ancs_status(node))),
        ("POST", "/api/v1/ancs/connect") => post_ancs_connect(node).await,
        ("POST", "/api/v1/ancs/disconnect") => {
            Ok(json(200, &crate::apiv1::model::ancs_disconnect(node)))
        }
        ("POST", "/api/v1/ancs/allow") => post_ancs_allow(node, body).await,
        ("DELETE", "/api/v1/ancs/allow") => delete_ancs_allow(node, query, body).await,
        ("POST", "/api/v1/ancs/rules/clear") => {
            Ok(json(200, &crate::apiv1::model::ancs_clear_rules(node)))
        }
        // §165: input tunnel domain.
        ("GET", "/api/v1/input") => get_input_status(node).await,
        ("GET", "/api/v1/input/trace") => get_input_trace(node).await,
        ("POST", "/api/v1/input/start") => post_input_start(node, body).await,
        ("POST", "/api/v1/input/stop") => post_input_stop(node).await,
        ("GET", "/api/v1/input/tunnel") => get_input_tunnel(node).await,
        ("POST", "/api/v1/input/tunnel/attach") => post_input_attach(node, query, body).await,
        ("POST", "/api/v1/input/tunnel/release") => post_input_release(node, query, body).await,
        ("GET", "/api/v1/input/policy") => Ok(json(200, &crate::apiv1::model::input_policy(node))),
        ("PATCH", "/api/v1/input/policy") => patch_input_policy(node, query, body).await,
        ("GET", "/api/v1/input/gesture") => Ok(json(200, &crate::apiv1::model::gesture_map(node))),
        ("PATCH", "/api/v1/input/gesture") => patch_input_gesture(node, body).await,
        ("GET", "/api/v1/input/lock") => get_input_lock(node).await,
        ("POST", "/api/v1/input/lock") => post_input_lock(node, body).await,
        ("POST", "/api/v1/input/jump") => post_input_jump(node, body).await,
        ("GET", "/api/v1/input/hotkeys") => get_input_hotkeys(node).await,
        ("PATCH", "/api/v1/input/hotkeys") => patch_input_hotkeys(node, body).await,
        ("POST", "/api/v1/input/hotkeys/suspend") => post_input_hotkeys_suspend(node, body).await,
        // ADR-138: embedded remote desktop session & control domain.
        ("GET", "/api/v1/remote/session") => get_remote_session_status(node).await,
        ("POST", "/api/v1/remote/session/start") => post_remote_session_start(node, body).await,
        ("POST", "/api/v1/remote/session/stop") => post_remote_session_stop(node, body).await,
        ("POST", "/api/v1/remote/session/input") => post_remote_session_input(node, body).await,
        ("PATCH", "/api/v1/remote/session/preset") => patch_remote_session_preset(node, body).await,
        ("GET", "/api/v1/remote/session/audio") => get_remote_session_audio(node).await,
        ("PATCH", "/api/v1/remote/session/audio") => patch_remote_session_audio(node, body).await,
        // §165: handoff (URL/resource inbox) domain.
        ("POST", "/api/v1/handoff/send") => post_handoff_send(node, query, body).await,
        ("POST", "/api/v1/handoff/send/multi") => post_handoff_send_multi(node, query, body).await,
        ("GET", "/api/v1/handoff/inbox") => get_handoff_inbox(node, query),
        ("POST", "/api/v1/handoff/inbox/open") => post_handoff_inbox_open(node, query, body).await,
        ("POST", "/api/v1/handoff/inbox/dismiss") => {
            post_handoff_inbox_dismiss(node, query, body).await
        }
        ("DELETE", "/api/v1/handoff/inbox") => delete_handoff_inbox(node).await,
        ("GET", "/api/v1/handoff/policy") => {
            Ok(json(200, &crate::apiv1::model::handoff_policy(node)))
        }
        ("PATCH", "/api/v1/handoff/policy") => patch_handoff_policy(node, query, body).await,
        // §165: focus (DND / quiet hours) domain.
        ("GET", "/api/v1/focus/state") => Ok(json(200, &crate::apiv1::model::focus_state(node))),
        ("POST", "/api/v1/focus/state") => post_focus_state(node, query, body).await,
        ("GET", "/api/v1/focus/peers") => Ok(json(200, &crate::apiv1::model::focus_peers(node))),
        ("POST", "/api/v1/focus/sync") => post_focus_sync(node).await,
        ("GET", "/api/v1/focus/policy") => Ok(json(200, &crate::apiv1::model::focus_policy(node))),
        ("PATCH", "/api/v1/focus/policy") => patch_focus_policy(node, query, body).await,
        // §165: camera (virtual camera streaming) domain.
        ("GET", "/api/v1/camera") => Ok(json(200, &crate::apiv1::model::camera_status(node))),
        ("POST", "/api/v1/camera/attach") => post_camera_attach(node, query, body).await,
        ("POST", "/api/v1/camera/detach") => post_camera_detach(node, query, body).await,
        ("GET", "/api/v1/camera/policy") => {
            Ok(json(200, &crate::apiv1::model::camera_policy(node)))
        }
        ("PATCH", "/api/v1/camera/policy") => patch_camera_policy(node, query, body).await,
        // §165: mic (virtual microphone / intercom) domain.
        ("GET", "/api/v1/mic") => Ok(json(200, &crate::apiv1::model::mic_status(node))),
        ("POST", "/api/v1/mic/attach") => post_mic_attach(node, query, body).await,
        ("POST", "/api/v1/mic/detach") => post_mic_detach(node, query, body).await,
        ("GET", "/api/v1/mic/policy") => Ok(json(200, &crate::apiv1::model::mic_policy(node))),
        ("PATCH", "/api/v1/mic/policy") => patch_mic_policy(node, query, body).await,
        // §165: audio routing domain.
        ("GET", "/api/v1/audio") => Ok(json(200, &crate::apiv1::model::audio_status(node))),
        ("POST", "/api/v1/audio/attach") => post_audio_attach(node, query, body).await,
        ("POST", "/api/v1/audio/detach") => post_audio_detach(node, query, body).await,
        ("GET", "/api/v1/audio/policy") => Ok(json(200, &crate::apiv1::model::audio_policy(node))),
        ("PATCH", "/api/v1/audio/policy") => patch_audio_policy(node, query, body).await,
        // §165: locate (find-my ringing) domain.
        ("GET", "/api/v1/locate/status") => {
            Ok(json(200, &crate::apiv1::model::locate_status(node)))
        }
        ("POST", "/api/v1/locate/ring") => post_locate_ring(node, query, body).await,
        ("POST", "/api/v1/locate/stop") => post_locate_stop(node, query, body).await,
        ("GET", "/api/v1/locate/policy") => {
            Ok(json(200, &crate::apiv1::model::locate_policy(node)))
        }
        ("PATCH", "/api/v1/locate/policy") => patch_locate_policy(node, query, body).await,
        // §165: virtual display domain.
        ("GET", "/api/v1/display/virtual") => {
            Ok(json(200, &crate::apiv1::model::display_status(node)))
        }
        ("POST", "/api/v1/display/virtual/attach") => post_display_attach(node, query, body).await,
        ("POST", "/api/v1/display/virtual/detach") => post_display_detach(node, query, body).await,
        ("GET", "/api/v1/display/virtual/policy") => {
            Ok(json(200, &crate::apiv1::model::display_policy(node)))
        }
        ("PATCH", "/api/v1/display/virtual/policy") => {
            patch_display_policy(node, query, body).await
        }
        // §167: screen streaming domain.
        ("GET", "/api/v1/screen") => get_screen_status(node).await,
        ("GET", "/api/v1/screen/frame") => get_screen_frame(node, query).await,
        ("GET", "/api/v1/screen/frame/h264") => get_screen_frame_h264(node, query).await,
        ("POST", "/api/v1/screen/allow") => Ok(json(
            200,
            &crate::apiv1::model::screen_control_of(node.screen_allow_reported()),
        )),
        ("POST", "/api/v1/screen/revoke") => Ok(json(
            200,
            &crate::apiv1::model::screen_control_of(node.screen_revoke_reported()),
        )),
        ("POST", "/api/v1/screen/start") => post_screen_start(node, body).await,
        ("POST", "/api/v1/screen/stop") => match node.screen_stop_reported().await {
            Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_control_of(rep))),
            Err(e) => Err(core_error(e)),
        },
        ("POST", "/api/v1/screen/keyframe") => {
            match node.screen_keyframe_request_reported().await {
                Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_control_of(rep))),
                Err(e) => Err(core_error(e)),
            }
        }
        ("GET", "/api/v1/screen/displays") => Ok(json(
            200,
            &crate::apiv1::model::screen_displays_of(node.screen_display_report()),
        )),
        ("POST", "/api/v1/screen/switch") => post_screen_switch(node, body).await,
        ("GET", "/api/v1/screen/privacy") => Ok(json(
            200,
            &crate::apiv1::model::screen_privacy_of(node.screen_privacy_report()),
        )),
        ("PATCH", "/api/v1/screen/privacy") => patch_screen_privacy(node, body).await,
        ("GET", "/api/v1/screen/recording") => Ok(json(
            200,
            &crate::apiv1::model::screen_recording_of(
                node.screen_recording_report(),
                include_screen_paths,
            ),
        )),
        ("POST", "/api/v1/screen/recording/start") => {
            post_screen_recording_start(node, body, include_screen_paths).await
        }
        ("POST", "/api/v1/screen/recording/stop") => match node.screen_stop_recording().await {
            Ok(rep) => Ok(json(
                200,
                &crate::apiv1::model::screen_recording_of(rep, include_screen_paths),
            )),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/screen/recording/replay") => {
            get_screen_recording_replay(node, query, include_screen_paths).await
        }
        ("GET", "/api/v1/screen/recording/snapshot") => {
            screen_recording_snapshot(node, query, &[], false, include_screen_paths).await
        }
        ("POST", "/api/v1/screen/recording/snapshot") => {
            screen_recording_snapshot(node, query, body, true, include_screen_paths).await
        }
        ("GET", "/api/v1/screen/playback") => Ok(json(
            200,
            &crate::apiv1::model::screen_playback_of(
                node.screen_playback_report(),
                include_screen_paths,
            ),
        )),
        ("POST", "/api/v1/screen/playback/start") => {
            post_screen_playback_start(node, body, include_screen_paths).await
        }
        ("POST", "/api/v1/screen/playback/pause") => match node.screen_playback_pause() {
            Ok(rep) => Ok(json(
                200,
                &crate::apiv1::model::screen_playback_of(rep, include_screen_paths),
            )),
            Err(e) => Err(core_error(e)),
        },
        ("POST", "/api/v1/screen/playback/resume") => match node.screen_playback_resume() {
            Ok(rep) => Ok(json(
                200,
                &crate::apiv1::model::screen_playback_of(rep, include_screen_paths),
            )),
            Err(e) => Err(core_error(e)),
        },
        ("POST", "/api/v1/screen/playback/stop") => match node.screen_playback_stop() {
            Ok(rep) => Ok(json(
                200,
                &crate::apiv1::model::screen_playback_of(rep, include_screen_paths),
            )),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/screen/snapshot") => {
            get_screen_snapshot(node, query, include_screen_paths).await
        }
        ("POST", "/api/v1/screen/snapshot") => {
            post_screen_snapshot(node, body, include_screen_paths).await
        }
        ("GET", "/api/v1/screen/laser") => Ok(json(200, &screen_laser_report_of(node))),
        ("POST", "/api/v1/screen/laser") => post_screen_laser(node, body).await,
        ("GET", "/api/v1/screen/annotation") => Ok(json(
            200,
            &crate::apiv1::model::screen_annotations_of(node.screen_annotation_report()),
        )),
        ("POST", "/api/v1/screen/annotation") => post_screen_annotation(node, body).await,
        ("DELETE", "/api/v1/screen/annotation") => match node.screen_clear_annotations().await {
            Ok(()) => Ok(json(
                200,
                &crate::apiv1::model::screen_annotations_of(node.screen_annotation_report()),
            )),
            Err(e) => Err(core_error(e)),
        },
        ("POST", "/api/v1/screen/whiteboard/undo") => post_screen_whiteboard_undo(node, body).await,
        ("POST", "/api/v1/screen/whiteboard/redo") => post_screen_whiteboard_redo(node, body).await,
        ("POST", "/api/v1/screen/whiteboard/clear") => {
            match node.screen_clear_annotations().await {
                Ok(()) => Ok(json(
                    200,
                    &crate::apiv1::model::screen_annotations_of(node.screen_annotation_report()),
                )),
                Err(e) => Err(core_error(e)),
            }
        }
        ("POST", "/api/v1/screen/whiteboard/import") => {
            post_screen_whiteboard_import(node, body).await
        }
        ("GET", "/api/v1/screen/whiteboard/export") => {
            get_screen_whiteboard_export(node, query).await
        }
        ("POST", "/api/v1/screen/whiteboard/export") => {
            post_screen_whiteboard_export(node, body).await
        }
        ("GET", "/api/v1/screen/whiteboard/policy") => Ok(json(
            200,
            &ScreenWhiteboardPolicyView {
                policy: crate::apiv1::model::whiteboard_policy_dto_of(
                    node.screen_whiteboard_get_policy(),
                ),
            },
        )),
        ("PATCH", "/api/v1/screen/whiteboard/policy") => {
            patch_screen_whiteboard_policy(node, body).await
        }
        ("GET", "/api/v1/screen/watermark") => Ok(json(
            200,
            &crate::apiv1::model::screen_watermark_of(node.screen_watermark_report()),
        )),
        ("PATCH", "/api/v1/screen/watermark") => patch_screen_watermark(node, body).await,
        ("POST", "/api/v1/screen/watermark/enable") => {
            post_screen_watermark_enable(node, body).await
        }
        ("POST", "/api/v1/screen/watermark/disable") => match node.screen_disable_watermark().await
        {
            Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_watermark_of(rep))),
            Err(e) => Err(core_error(e)),
        },
        ("POST", "/api/v1/screen/probe/trigger") => post_screen_probe_trigger(node, body).await,
        ("POST", "/api/v1/screen/sync/trigger") => post_screen_sync_trigger(node).await,
        ("POST", "/api/v1/screen/svc/drop-t1") => post_screen_svc_drop_t1(node, body).await,
        ("POST", "/api/v1/screen/ltr/anchor") => match node.screen_anchor_ltr().await {
            Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_ltr_of(rep))),
            Err(e) => Err(core_error(e)),
        },
        ("POST", "/api/v1/screen/ltr/recover") => match node.screen_request_ltr_recovery().await {
            Ok(rep) => Ok(json(200, &crate::apiv1::model::screen_ltr_of(rep))),
            Err(e) => Err(core_error(e)),
        },
        ("GET", "/api/v1/screen/cursor") => Ok(json(
            200,
            &crate::apiv1::model::screen_cursor_of(node.screen_cursor_report()),
        )),
        ("PATCH", "/api/v1/screen/cursor") => patch_screen_cursor(node, body).await,
        ("GET", "/api/v1/screen/trendline") => Ok(json(
            200,
            &crate::apiv1::model::screen_trendline_of(node.screen_trendline_report()),
        )),
        ("PATCH", "/api/v1/screen/trendline") => patch_screen_trendline(node, body).await,
        ("GET", "/api/v1/screen/squelch") => Ok(json(
            200,
            &crate::apiv1::model::screen_squelch_of(node.screen_squelch_report()),
        )),
        ("PATCH", "/api/v1/screen/squelch") => patch_screen_squelch(node, body).await,
        ("GET", "/api/v1/screen/fec") => Ok(json(
            200,
            &crate::apiv1::model::screen_fec_of(node.screen_fec_report()),
        )),
        ("PATCH", "/api/v1/screen/fec") => patch_screen_fec(node, body).await,
        ("GET", "/api/v1/screen/pacer") => Ok(json(
            200,
            &crate::apiv1::model::screen_pacer_of(node.screen_pacer_report()),
        )),
        ("PATCH", "/api/v1/screen/pacer") => patch_screen_pacer(node, body).await,
        ("GET", "/api/v1/screen/harq") => Ok(json(
            200,
            &crate::apiv1::model::screen_harq_of(node.screen_harq_report()),
        )),
        ("PATCH", "/api/v1/screen/harq") => patch_screen_harq(node, body).await,
        ("GET", "/api/v1/screen/twcc") => Ok(json(
            200,
            &crate::apiv1::model::screen_twcc_of(node.screen_twcc_report()),
        )),
        ("PATCH", "/api/v1/screen/twcc") => patch_screen_twcc(node, body).await,
        ("GET", "/api/v1/screen/sync") => Ok(json(
            200,
            &crate::apiv1::model::screen_sync_of(node.screen_sync_report()),
        )),
        ("PATCH", "/api/v1/screen/sync") => patch_screen_sync(node, body).await,
        ("GET", "/api/v1/screen/latency") => Ok(json(
            200,
            &crate::apiv1::model::screen_latency_of(node.screen_latency_report()),
        )),
        ("PATCH", "/api/v1/screen/latency") => patch_screen_latency(node, body).await,
        ("DELETE", "/api/v1/screen/latency") => delete_screen_latency(node).await,
        ("GET", "/api/v1/screen/tuning") => Ok(json(
            200,
            &crate::apiv1::model::screen_tuning_of(node.screen_tuning_report()),
        )),
        ("PATCH", "/api/v1/screen/tuning") => patch_screen_tuning(node, body).await,
        ("DELETE", "/api/v1/screen/tuning") => delete_screen_tuning(node).await,
        ("GET", "/api/v1/screen/playout") => Ok(json(
            200,
            &crate::apiv1::model::screen_playout_of(node.screen_playout_report()),
        )),
        ("PATCH", "/api/v1/screen/playout") => patch_screen_playout(node, body).await,
        ("GET", "/api/v1/screen/matrix") => Ok(json(
            200,
            &crate::apiv1::model::screen_matrix_of(node.screen_matrix_report()),
        )),
        ("PATCH", "/api/v1/screen/matrix") => patch_screen_matrix(node, body).await,
        ("GET", "/api/v1/screen/bitrate") => Ok(json(
            200,
            &crate::apiv1::model::screen_bitrate_of(node.screen_bitrate_report()),
        )),
        ("PATCH", "/api/v1/screen/bitrate") => patch_screen_bitrate(node, body).await,
        ("GET", "/api/v1/screen/fps") => Ok(json(
            200,
            &crate::apiv1::model::screen_fps_of(node.screen_fps_report()),
        )),
        ("PATCH", "/api/v1/screen/fps") => patch_screen_fps(node, body).await,
        ("GET", "/api/v1/screen/scale") => Ok(json(
            200,
            &crate::apiv1::model::screen_scale_of(node.screen_scale_report()),
        )),
        ("PATCH", "/api/v1/screen/scale") => patch_screen_scale(node, body).await,
        ("GET", "/api/v1/screen/profile") => Ok(json(
            200,
            &crate::apiv1::model::screen_profile_of(node.screen_profile_report()),
        )),
        ("PATCH", "/api/v1/screen/profile") => patch_screen_profile(node, body).await,
        ("GET", "/api/v1/screen/color") => Ok(json(
            200,
            &crate::apiv1::model::screen_color_of(node.screen_color_report()),
        )),
        ("PATCH", "/api/v1/screen/color") => patch_screen_color(node, body).await,
        ("DELETE", "/api/v1/screen/color") => delete_screen_color(node).await,
        ("GET", "/api/v1/screen/delta") => Ok(json(
            200,
            &crate::apiv1::model::screen_delta_of(node.screen_delta_report()),
        )),
        ("PATCH", "/api/v1/screen/delta") => patch_screen_delta(node, body).await,
        ("DELETE", "/api/v1/screen/delta") => delete_screen_delta(node).await,
        ("GET", "/api/v1/screen/metric") => Ok(json(
            200,
            &crate::apiv1::model::screen_quality_metric_of(node.screen_quality_metric_report()),
        )),
        ("PATCH", "/api/v1/screen/metric") => patch_screen_metric(node, body).await,
        ("DELETE", "/api/v1/screen/metric") => delete_screen_metric(node).await,
        ("GET", "/api/v1/screen/qoe") => Ok(json(
            200,
            &crate::apiv1::model::screen_qoe_of(node.screen_qoe_report()),
        )),
        ("PATCH", "/api/v1/screen/qoe") => patch_screen_qoe(node, body).await,
        ("DELETE", "/api/v1/screen/qoe") => delete_screen_qoe(node).await,
        ("GET", "/api/v1/screen/pir") => Ok(json(
            200,
            &crate::apiv1::model::screen_pir_of(node.screen_pir_report()),
        )),
        ("PATCH", "/api/v1/screen/pir") => patch_screen_pir(node, body).await,
        ("DELETE", "/api/v1/screen/pir") => delete_screen_pir(node).await,
        ("GET", "/api/v1/screen/motion") => Ok(json(
            200,
            &crate::apiv1::model::screen_motion_of(node.screen_motion_report()),
        )),
        ("PATCH", "/api/v1/screen/motion") => patch_screen_motion(node, body).await,
        ("DELETE", "/api/v1/screen/motion") => delete_screen_motion(node).await,
        ("GET", "/api/v1/screen/roi") => Ok(json(
            200,
            &crate::apiv1::model::screen_roi_of(node.screen_roi_report()),
        )),
        ("PATCH", "/api/v1/screen/roi") => patch_screen_roi(node, body).await,
        ("DELETE", "/api/v1/screen/roi") => delete_screen_roi(node).await,
        ("GET", "/api/v1/screen/focus") => Ok(json(
            200,
            &crate::apiv1::model::screen_focus_of(node.screen_focus_report()),
        )),
        ("PATCH", "/api/v1/screen/focus") => patch_screen_focus(node, body).await,
        ("DELETE", "/api/v1/screen/focus") => delete_screen_focus(node).await,
        ("GET", "/api/v1/screen/tile") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_of(node.screen_tile_report()),
        )),
        ("PATCH", "/api/v1/screen/tile") => patch_screen_tile(node, body).await,
        ("DELETE", "/api/v1/screen/tile") => delete_screen_tile(node).await,
        ("GET", "/api/v1/screen/tile/cache") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_cache_of(node.screen_tile_cache_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/cache") => patch_screen_tile_cache(node, body).await,
        ("DELETE", "/api/v1/screen/tile/cache") => delete_screen_tile_cache(node).await,
        ("GET", "/api/v1/screen/tile/palette") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_palette_of(node.screen_tile_palette_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/palette") => patch_screen_tile_palette(node, body).await,
        ("DELETE", "/api/v1/screen/tile/palette") => delete_screen_tile_palette(node).await,
        ("GET", "/api/v1/screen/tile/predict") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_predict_of(node.screen_tile_predict_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/predict") => patch_screen_tile_predict(node, body).await,
        ("DELETE", "/api/v1/screen/tile/predict") => delete_screen_tile_predict(node).await,
        ("GET", "/api/v1/screen/tile/present") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_present_of(node.screen_tile_present_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/present") => patch_screen_tile_present(node, body).await,
        ("DELETE", "/api/v1/screen/tile/present") => delete_screen_tile_present(node).await,
        ("GET", "/api/v1/screen/tile/nack") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_nack_of(node.screen_tile_nack_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/nack") => patch_screen_tile_nack(node, body).await,
        ("DELETE", "/api/v1/screen/tile/nack") => delete_screen_tile_nack(node).await,
        ("GET", "/api/v1/screen/tile/saliency") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_saliency_of(node.screen_tile_saliency_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/saliency") => patch_screen_tile_saliency(node, body).await,
        ("DELETE", "/api/v1/screen/tile/saliency") => delete_screen_tile_saliency(node).await,
        ("GET", "/api/v1/screen/tile/lod") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_lod_of(node.screen_tile_lod_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/lod") => patch_screen_tile_lod(node, body).await,
        ("DELETE", "/api/v1/screen/tile/lod") => delete_screen_tile_lod(node).await,
        ("GET", "/api/v1/screen/tile/batch") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_batch_of(node.screen_tile_batch_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/batch") => patch_screen_tile_batch(node, body).await,
        ("DELETE", "/api/v1/screen/tile/batch") => delete_screen_tile_batch(node).await,
        ("GET", "/api/v1/screen/tile/motion") => Ok(json(
            200,
            &crate::apiv1::model::screen_tile_motion_of(node.screen_tile_motion_report()),
        )),
        ("PATCH", "/api/v1/screen/tile/motion") => patch_screen_tile_motion(node, body).await,
        ("DELETE", "/api/v1/screen/tile/motion") => delete_screen_tile_motion(node).await,
        ("GET", "/api/v1/screen/ltr") => Ok(json(
            200,
            &crate::apiv1::model::screen_ltr_of(node.screen_ltr_report()),
        )),
        ("PATCH", "/api/v1/screen/ltr") => patch_screen_ltr(node, body).await,
        ("DELETE", "/api/v1/screen/ltr") => delete_screen_ltr(node).await,
        ("GET", "/api/v1/screen/svc") => Ok(json(
            200,
            &crate::apiv1::model::screen_svc_of(node.screen_svc_report()),
        )),
        ("PATCH", "/api/v1/screen/svc") => patch_screen_svc(node, body).await,
        ("DELETE", "/api/v1/screen/svc") => delete_screen_svc(node).await,
        ("GET", "/api/v1/screen/probe") => Ok(json(
            200,
            &crate::apiv1::model::screen_probe_of(node.screen_probe_report()),
        )),
        ("PATCH", "/api/v1/screen/probe") => patch_screen_probe(node, body).await,

        ("GET", "/api/v1/profiles") => Ok(json(
            200,
            &crate::apiv1::model::peer_profiles(
                node,
                profile_filter(query, "tag"),
                profile_filter(query, "group"),
                profile_filter(query, "type"),
            ),
        )),
        ("GET", p) if profile_item(p).is_some() => {
            profile_json(node, &profile_item(p).unwrap_or_default())
        }
        ("PATCH", p) if profile_item(p).is_some() => {
            patch_profile(node, &profile_item(p).unwrap_or_default(), body)
        }
        ("GET", "/api/v1/caps") => Ok(json(200, &crate::apiv1::model::local_caps(node))),
        ("PATCH", "/api/v1/caps") => patch_caps(node, body).await,
        ("GET", "/api/v1/caps/peers") => match crate::apiv1::model::peer_caps_all(node) {
            Ok(peers) => Ok(json(200, &peers)),
            Err(e) => Err(core_error(e)),
        },
        // §156b: topology domain.
        ("GET", "/api/v1/topology") => Ok(json(200, &crate::apiv1::model::topology(node))),
        ("PUT", "/api/v1/topology/layout") => put_topology_layout(node, body).await,
        ("GET", "/api/v1/topology/peers") => {
            Ok(json(200, &crate::apiv1::model::peer_topologies(node)))
        }
        ("GET", "/api/v1/topology/policy") => {
            Ok(json(200, &crate::apiv1::model::topology_policy(node)))
        }
        ("PATCH", "/api/v1/topology/policy") => patch_topology_policy(node, body),
        ("POST", "/api/v1/topology/links") => post_topology_link(node, body).await,
        ("POST", "/api/v1/topology/unlinks") => post_topology_unlink(node, body).await,
        ("POST", "/api/v1/topology/sync") => post_topology_sync(node).await,
        ("PATCH", "/api/v1/topology/config") => patch_topology_config(node, body).await,
        // §156b: routes / network domain.
        ("GET", "/api/v1/routes") => Ok(json(200, &crate::apiv1::model::routes(node))),
        ("POST", "/api/v1/routes") => post_route(node, body),
        ("DELETE", "/api/v1/routes") => delete_route(node, query),
        ("GET", "/api/v1/net") => Ok(json(200, &crate::apiv1::model::network(node))),
        ("POST", "/api/v1/net/refresh") => {
            let rep = node.refresh_network().await;
            Ok(json(200, &crate::apiv1::model::network_refresh(rep)))
        }
        // §160: discovery + daemon lifecycle.
        ("GET", "/api/v1/discovery") => Ok(json(200, &crate::apiv1::model::discovery(node))),
        ("POST", "/api/v1/discovery") => {
            Ok(json(200, &crate::apiv1::model::discovery_rescan(node)))
        }
        ("POST", "/api/v1/system/shutdown") => Ok(post_system_shutdown(node)),
        ("POST", "/api/v1/system/restart") => post_system_restart(node, body).await,
        ("GET", "/api/v1/system/update") => Ok(json(200, &node.update_status_v1())),
        ("PATCH", "/api/v1/system/update") => patch_system_update(node, body),
        ("POST", "/api/v1/system/update/check") => post_system_update_check(node, body).await,
        ("POST", "/api/v1/system/update/apply") => post_system_update_apply(node, body),
        // §161: notify domain.
        ("POST", "/api/v1/notify") => post_notify_send(node, body).await,
        ("GET", "/api/v1/notify/candidates") => get_notify_candidates(node, query).await,
        ("GET", "/api/v1/notify/replies") => Ok(get_notify_replies(node)),
        ("GET", "/api/v1/notify/config") => Ok(get_notify_config(node)),
        ("PATCH", "/api/v1/notify/config") => Ok(patch_notify_config(node, query, body)),
        ("POST", "/api/v1/notify/dismissals") => post_notify_dismiss(node, query, body).await,
        ("POST", "/api/v1/notify/otp") => Ok(post_notify_otp(node, body)),
        ("POST", "/api/v1/notify/open") => Ok(post_notify_open(node, body)),
        ("POST", "/api/v1/notify/test") => Ok(post_notify_test(node, query, body)),
        ("POST", "/api/v1/notify/copies") => post_notify_copy(node, body).await,
        ("POST", "/api/v1/notify/insertions") => Ok(post_notify_insert(node, body)),
        // §161: reply domain.
        ("POST", "/api/v1/replies") => post_notify_reply(node, body).await,
        ("POST", "/api/v1/replies/take") => Ok(post_notify_reply_take(node, body)),
        // §161: message domain.
        ("GET", "/api/v1/messages") => get_message_history(node, query, body).await,
        ("POST", "/api/v1/messages") => post_message_send(node, query, body).await,
        ("DELETE", "/api/v1/messages") => post_message_clear(node, query, body).await,
        ("GET", p) if matches!(device_action(p), Some((_, "caps"))) => peer_caps_json(
            node,
            &device_action(p).map(|(id, _)| id).unwrap_or_default(),
        ),
        ("GET", p) if device_item(p).is_some() => {
            Ok(device_json(node, &device_item(p).unwrap_or_default()))
        }
        ("PATCH", p) if device_item(p).is_some() => {
            patch_device(node, &device_item(p).unwrap_or_default(), body)
        }
        ("DELETE", p) if device_item(p).is_some() => {
            forget_device(node, &device_item(p).unwrap_or_default()).await
        }
        (m, p) => match (m, device_action(p)) {
            ("POST", Some((id, "connect"))) => connect_device(node, &id, body).await,
            ("POST", Some((id, "ping"))) => ping_device(node, &id).await,
            ("POST", Some((id, "probe"))) => probe_device(node, &id, body).await,
            ("POST", Some((id, "disconnect"))) => disconnect_device(node, &id).await,
            ("POST", Some((id, "block"))) => block_device(node, &id, body).await,
            ("DELETE", Some((id, "block"))) => unblock_device(node, &id).await,
            _ => match (m, transfer_action(p)) {
                ("POST", Some((id, "cancel"))) => cancel_transfer(node, id).await,
                _ => match (m, inbox_content_item(p)) {
                    // §162b: raw file bytes (legacy inbox download route).
                    ("GET", Some(name)) => get_inbox_content(node, &name),
                    _ => match (m, inbox_open_action(p)) {
                        ("POST", Some(name)) => open_inbox_file(node, &name, body, granted).await,
                        _ => match (m, inbox_item(p)) {
                            ("DELETE", Some(name)) => delete_inbox_file(node, &name),
                            _ => Ok(match allowed(path) {
                                Some(methods) => error(
                                    ErrorCode::MethodNotAllowed,
                                    format!("{method} not allowed; use {}", methods.join(", ")),
                                )
                                .with_header("Allow", methods.join(", ")),
                                None => {
                                    error(ErrorCode::NotFound, format!("no such resource: {path}"))
                                }
                            }),
                        },
                    },
                },
            },
        },
    };
    result.unwrap_or_else(|e| e)
}

pub(super) type Handled = Result<UiResponse, UiResponse>;

mod actions_bench;
mod clip_audit;
mod devices_mesh;
mod files;
mod input_continuity;
mod media_power_ancs;
mod notify_messages;
mod peripherals;
mod screen;
#[cfg(test)]
mod tests;

use actions_bench::*;
use clip_audit::*;
use devices_mesh::*;
#[allow(unused_imports)]
pub(in crate::uihttp) use files::redact_inbox_open_path;
use files::*;
use input_continuity::*;
use media_power_ancs::*;
use notify_messages::*;
use peripherals::*;
use screen::*;

/// Keep-alive comment interval; also how fast a dead client is noticed.
/// §147: must stay well under `TRAY_TAKEOVER_RECLAIM_MS` (10s) — on a
/// silent link the ping is the only feed of the §6.3 reclaim window, and
/// the old 15s value could never feed a 10s window (every claim was
/// reclaimed out from under a live shell).
const PING: std::time::Duration = std::time::Duration::from_secs(5);

/// `GET /api/v1/events`: snapshot (or `Last-Event-ID` replay), then live
/// frames. `?topics=a,b` filters; snapshots always pass. A subscriber that
/// falls behind the broadcast buffer is disconnected and resumes by id.
pub(super) async fn events(
    stream: &mut TcpStream,
    node: &Node,
    hub: &Arc<EventHub>,
    query: Option<&str>,
    header_last_id: Option<u64>,
    is_tray_client: bool,
    tier: Option<crate::apitoken::Tier>,
) -> std::io::Result<()> {
    let params = query.map(super::parse_query_map).unwrap_or_default();
    let topics = match params.get("topics").map(|t| Topic::parse_list(t)) {
        None => None,
        Some(Ok(list)) => Some(list),
        Some(Err(bad)) => {
            let resp = error(ErrorCode::BadRequest, format!("unknown topic: {bad}"));
            return write_http_response(stream, &resp).await;
        }
    };
    let wanted = |f: &Frame| match (&topics, f.topic) {
        (Some(list), Some(t)) => list.contains(&t),
        _ => true,
    };
    let last_id =
        header_last_id.or_else(|| params.get("last_event_id").and_then(|v| v.parse().ok()));
    let mut sub = hub.subscribe(last_id);

    // §6.3 tray takeover: only a Write-tier Tauri shell SSE subscriber IS shell
    // activity. Mark it seen, hold the active-SSE guard, and feed the reclaim
    // watchdog once per accepted connection; the frame and ping loops below
    // keep feeding it while the Tauri stream lives. Dashboard/CLI/Read-only
    // SSE clients must not spoof keepalive.
    let is_tray_client = is_tray_client && tier >= Some(crate::apitoken::Tier::Write);
    let _tray_guard = is_tray_client.then(|| node.enter_tray_sse());
    if is_tray_client {
        node.tray_keepalive();
        node.mark_tray_sse_seen();
    }

    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/event-stream; charset=utf-8\r\n\
         Cache-Control: no-cache, no-transform\r\n\
         Connection: keep-alive\r\n\
         {}: {}\r\n\
         {}: {}\r\n\r\n\
         retry: 2000\n\n",
        tetherly_api::API_HEADER,
        API_VERSION,
        tetherly_api::VERSION_HEADER,
        env!("CARGO_PKG_VERSION"),
    );
    write_sse_timeout(stream, head.as_bytes()).await?;

    let mut sent = sub.current;
    match sub.replay.take() {
        Some(frames) => {
            for f in frames.iter().filter(|f| wanted(f)) {
                write_sse_timeout(stream, f.sse().as_bytes()).await?;
            }
            sent = frames.last().map_or(sent, |f| f.seq.max(sent));
        }
        None => {
            let snapshot = crate::apiv1::model::snapshot(node).await;
            let frame = Frame::new(sub.current, &Event::Snapshot { snapshot });
            write_sse_timeout(stream, frame.sse().as_bytes()).await?;
        }
    }
    stream.flush().await?;

    let mut shutdown = node.shutdown_signal();
    let mut ping = tokio::time::interval(PING);
    ping.tick().await;
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            res = sub.rx.recv() => match res {
                Ok(f) => {
                    if f.seq <= sent {
                        continue;
                    }
                    sent = f.seq;
                    if wanted(&f) {
                        write_sse_timeout(stream, f.sse().as_bytes()).await?;
                        stream.flush().await?;
                    }
                    // Any forwarded frame on the Tauri shell SSE proves the shell is alive.
                    if is_tray_client {
                        node.tray_keepalive();
                    }
                }
                Err(RecvError::Lagged(_)) | Err(RecvError::Closed) => break,
            },
            _ = ping.tick() => {
                write_sse_timeout(stream, b": ping\n\n").await?;
                stream.flush().await?;
                // §147: the ping IS the silent link's keepalive feed — the
                // §6.3 contract says "per frame + ping", but this arm never
                // fed the window, so every claim died at the 10s mark.
                if is_tray_client {
                    node.tray_keepalive();
                }
            }
        }
    }
    Ok(())
}

/// §158: an SSE write that never completes (a wedged peer, not merely a slow
/// one) would stall this loop forever — the broadcast buffer then lags and
/// the lagged-client disconnect never fires. Each write gets a generous
/// budget (several ping periods); on timeout the stream is torn down and the
/// client reconnects via `Last-Event-ID`.
async fn write_sse_timeout(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    tokio::time::timeout(PING.saturating_mul(4), stream.write_all(bytes))
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "sse client stopped reading")
        })?
}
