// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// `POST /camera/attach` (§165): body wins over legacy query aliases.
pub(super) async fn post_camera_attach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<CameraAttachRequest>(body)?;
    if req.peer.is_none() {
        req.peer = q_str("peer")
            .or_else(|| q_str("peer_id"))
            .or_else(|| q_str("target"));
    }
    if req.lens_id.is_none() {
        req.lens_id = q_str("lens_id").or_else(|| q_str("lens"));
    }
    if req.width.is_none() {
        req.width = q_str("width").and_then(|s| s.parse().ok());
    }
    if req.height.is_none() {
        req.height = q_str("height").and_then(|s| s.parse().ok());
    }
    if req.fps.is_none() {
        req.fps = q_str("target_fps")
            .or_else(|| q_str("fps"))
            .and_then(|s| s.parse().ok());
    }
    if req.codec.is_none() {
        req.codec = q_str("codec");
    }
    if req.flashlight.is_none() {
        req.flashlight = q_str("flashlight")
            .or_else(|| q_str("torch"))
            .and_then(|s| s.parse().ok());
    }
    if req.zoom.is_none() {
        req.zoom = q_str("zoom").and_then(|s| s.parse().ok());
    }
    let codec = req
        .codec
        .as_deref()
        .map(tetherly_core::CameraCodec::from_str_lenient);
    match crate::apiv1::model::camera_attach(
        node,
        &req.peer.unwrap_or_default(),
        req.lens_id.as_deref(),
        req.width,
        req.height,
        req.fps,
        codec,
        req.flashlight,
        req.zoom,
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /camera/detach` (§165): body wins over legacy query.
pub(super) async fn post_camera_detach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let mut req = parse_body::<CameraDetachRequest>(body)?;
    if req.reason.is_none() {
        req.reason = qmap.get("reason").cloned();
    }
    match crate::apiv1::model::camera_detach(node, req.reason.as_deref()).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /camera/policy` (§165): sparse update; body wins over legacy
/// query aliases (`enable`/`allow_inbound`/`inbound`/`allow_capture`,
/// single-value `group`/`tag`/`type` append).
pub(super) async fn patch_camera_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<CameraPolicyPatch>(body)?;
    if patch.enabled.is_none() {
        patch.enabled = q_str("enabled")
            .or_else(|| q_str("enable"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_inbound_stream.is_none() {
        patch.allow_inbound_stream = q_str("allow_inbound_stream")
            .or_else(|| q_str("allow_inbound"))
            .or_else(|| q_str("inbound"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_remote_capture.is_none() {
        patch.allow_remote_capture = q_str("allow_remote_capture")
            .or_else(|| q_str("allow_capture"))
            .or_else(|| q_str("capture"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_resolution_width.is_none() {
        patch.max_resolution_width = q_str("max_resolution_width")
            .or_else(|| q_str("max_width"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_resolution_height.is_none() {
        patch.max_resolution_height = q_str("max_resolution_height")
            .or_else(|| q_str("max_height"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_fps.is_none() {
        patch.max_fps = q_str("max_fps").and_then(|s| s.parse().ok());
    }
    if patch.enforce_privacy_shutter_indicator.is_none() {
        patch.enforce_privacy_shutter_indicator = q_str("enforce_privacy_shutter_indicator")
            .or_else(|| q_str("shutter"))
            .and_then(|s| s.parse().ok());
    }
    if patch.idle_timeout_secs.is_none() {
        patch.idle_timeout_secs = q_str("idle_timeout_secs")
            .or_else(|| q_str("timeout"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allowed_groups.is_none() {
        patch.allowed_groups = q_str("group")
            .filter(|g| !g.trim().is_empty())
            .map(|g| vec![g]);
    }
    if patch.allowed_tags.is_none() {
        patch.allowed_tags = q_str("tag")
            .filter(|t| !t.trim().is_empty())
            .map(|t| vec![t]);
    }
    if patch.allowed_types.is_none() {
        patch.allowed_types = q_str("type")
            .or_else(|| q_str("device_type"))
            .map(|t| vec![t]);
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.camera_policy();
    if let Some(v) = patch.enabled {
        policy.enabled = v;
    }
    if let Some(v) = patch.allow_inbound_stream {
        policy.allow_inbound_stream = v;
    }
    if let Some(v) = patch.allow_remote_capture {
        policy.allow_remote_capture = v;
    }
    if let Some(v) = patch.max_resolution_width {
        policy.max_resolution_width = v;
    }
    if let Some(v) = patch.max_resolution_height {
        policy.max_resolution_height = v;
    }
    if let Some(v) = patch.max_fps {
        policy.max_fps = v;
    }
    if let Some(v) = patch.enforce_privacy_shutter_indicator {
        policy.enforce_privacy_shutter_indicator = v;
    }
    if let Some(v) = patch.idle_timeout_secs {
        policy.idle_timeout_secs = v;
    }
    let from_query = !qmap.is_empty();
    if let Some(mut g) = patch.allowed_groups {
        if from_query
            && g.first()
                .is_some_and(|first| !policy.allowed_groups.contains(first))
        {
            g.append(&mut policy.allowed_groups);
            g.sort();
            g.dedup();
        }
        policy.allowed_groups = g;
    }
    if let Some(mut t) = patch.allowed_tags {
        if from_query
            && t.first()
                .is_some_and(|first| !policy.allowed_tags.contains(first))
        {
            t.append(&mut policy.allowed_tags);
            t.sort();
            t.dedup();
        }
        policy.allowed_tags = t;
    }
    if let Some(types) = &patch.allowed_types {
        let mut parsed = Vec::new();
        for t in types {
            parsed.push(
                t.parse::<crate::store::DeviceType>()
                    .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?,
            );
        }
        if from_query {
            for ty in policy.allowed_types.drain(..) {
                if !parsed.contains(&ty) {
                    parsed.push(ty);
                }
            }
        }
        policy.allowed_types = parsed;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    match crate::apiv1::model::set_camera_policy(node, policy) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /audio/policy` (§165): sparse update; body wins over legacy query
/// aliases (`enable`/`allow_sink`/`sink`/`allow_outbound`/`routing`/
/// `max_volume`/`volume_limit`/`allow_spatial`/`spatial`/`timeout`/
/// `idle_timeout`, single-value `group`/`tag`/`type` append).
pub(super) async fn patch_audio_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<AudioPolicyPatch>(body)?;
    if patch.enabled.is_none() {
        patch.enabled = q_str("enabled")
            .or_else(|| q_str("enable"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_inbound_sink.is_none() {
        patch.allow_inbound_sink = q_str("allow_inbound_sink")
            .or_else(|| q_str("allow_sink"))
            .or_else(|| q_str("sink"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_outbound_routing.is_none() {
        patch.allow_outbound_routing = q_str("allow_outbound_routing")
            .or_else(|| q_str("allow_outbound"))
            .or_else(|| q_str("routing"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_volume_limit.is_none() {
        patch.max_volume_limit = q_str("max_volume_limit")
            .or_else(|| q_str("max_volume"))
            .or_else(|| q_str("volume_limit"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_spatial_rendering.is_none() {
        patch.allow_spatial_rendering = q_str("allow_spatial_rendering")
            .or_else(|| q_str("allow_spatial"))
            .or_else(|| q_str("spatial"))
            .and_then(|s| s.parse().ok());
    }
    if patch.idle_timeout_secs.is_none() {
        patch.idle_timeout_secs = q_str("idle_timeout_secs")
            .or_else(|| q_str("timeout"))
            .or_else(|| q_str("idle_timeout"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allowed_groups.is_none() {
        patch.allowed_groups = q_str("group")
            .or_else(|| q_str("allowed_group"))
            .filter(|g| !g.trim().is_empty())
            .map(|g| vec![g]);
    }
    if patch.allowed_tags.is_none() {
        patch.allowed_tags = q_str("tag")
            .or_else(|| q_str("allowed_tag"))
            .filter(|t| !t.trim().is_empty())
            .map(|t| vec![t]);
    }
    if patch.allowed_types.is_none() {
        patch.allowed_types = q_str("type")
            .or_else(|| q_str("device_type"))
            .map(|t| vec![t]);
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.audio_routing_policy();
    if let Some(v) = patch.enabled {
        policy.enabled = v;
    }
    if let Some(v) = patch.allow_inbound_sink {
        policy.allow_inbound_sink = v;
    }
    if let Some(v) = patch.allow_outbound_routing {
        policy.allow_outbound_routing = v;
    }
    if let Some(v) = patch.max_volume_limit {
        policy.max_volume_limit = v.min(100);
    }
    if let Some(v) = patch.allow_spatial_rendering {
        policy.allow_spatial_rendering = v;
    }
    if let Some(v) = patch.idle_timeout_secs {
        policy.idle_timeout_secs = v;
    }
    let from_query = !qmap.is_empty();
    if let Some(mut g) = patch.allowed_groups {
        if from_query
            && g.first()
                .is_some_and(|first| !policy.allowed_groups.contains(first))
        {
            g.append(&mut policy.allowed_groups);
            g.sort();
            g.dedup();
        }
        policy.allowed_groups = g;
    }
    if let Some(mut t) = patch.allowed_tags {
        if from_query
            && t.first()
                .is_some_and(|first| !policy.allowed_tags.contains(first))
        {
            t.append(&mut policy.allowed_tags);
            t.sort();
            t.dedup();
        }
        policy.allowed_tags = t;
    }
    if let Some(types) = &patch.allowed_types {
        let mut parsed = Vec::new();
        for t in types {
            parsed.push(
                t.parse::<crate::store::DeviceType>()
                    .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?,
            );
        }
        if from_query {
            for ty in policy.allowed_types.drain(..) {
                if !parsed.contains(&ty) {
                    parsed.push(ty);
                }
            }
        }
        policy.allowed_types = parsed;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    match crate::apiv1::model::set_audio_policy(node, policy) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /mic/attach` (§165): body wins over legacy query aliases
/// (`peer`/`peer_id`/`target`, `mic_id`/`mic`).
pub(super) async fn post_mic_attach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<MicAttachRequest>(body)?;
    if req.peer.is_none() {
        req.peer = q_str("peer")
            .or_else(|| q_str("peer_id"))
            .or_else(|| q_str("target"));
    }
    if req.mic_id.is_none() {
        req.mic_id = q_str("mic_id").or_else(|| q_str("mic"));
    }
    if req.mode.is_none() {
        req.mode = q_str("mode");
    }
    if req.codec.is_none() {
        req.codec = q_str("codec");
    }
    if req.sample_rate.is_none() {
        req.sample_rate = q_str("sample_rate").and_then(|s| s.parse().ok());
    }
    if req.channels.is_none() {
        req.channels = q_str("channels").and_then(|s| s.parse().ok());
    }
    if req.gain.is_none() {
        req.gain = q_str("gain").and_then(|s| s.parse().ok());
    }
    if req.muted.is_none() {
        req.muted = q_str("muted").and_then(|s| s.parse().ok());
    }
    if req.noise_suppression.is_none() {
        req.noise_suppression = q_str("noise_suppression")
            .or_else(|| q_str("ns"))
            .and_then(|s| s.parse().ok());
    }
    if req.echo_cancellation.is_none() {
        req.echo_cancellation = q_str("echo_cancellation")
            .or_else(|| q_str("aec"))
            .and_then(|s| s.parse().ok());
    }
    if req.auto_gain.is_none() {
        req.auto_gain = q_str("auto_gain")
            .or_else(|| q_str("agc"))
            .and_then(|s| s.parse().ok());
    }
    let mode = req
        .mode
        .as_deref()
        .map(tetherly_core::MicMode::from_str_lenient)
        .unwrap_or(tetherly_core::MicMode::VirtualMic);
    let codec = req
        .codec
        .as_deref()
        .map(tetherly_core::MicCodec::from_str_lenient);
    match crate::apiv1::model::mic_attach(
        node,
        &req.peer.unwrap_or_default(),
        req.mic_id.as_deref(),
        mode,
        codec,
        req.sample_rate,
        req.channels,
        req.gain,
        req.muted,
        req.noise_suppression,
        req.echo_cancellation,
        req.auto_gain,
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /mic/detach` (§165): body wins over legacy query.
pub(super) async fn post_mic_detach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let mut req = parse_body::<MicDetachRequest>(body)?;
    if req.reason.is_none() {
        req.reason = qmap.get("reason").cloned();
    }
    match crate::apiv1::model::mic_detach(node, req.reason.as_deref()).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /audio/attach` (§165): body wins over legacy query aliases
/// (`peer`/`peer_id`/`target`, `gain`/`volume`/`volume_gain`,
/// `x`/`spatial_x`, `y`/`spatial_y`, `z`/`spatial_z`).
pub(super) async fn post_audio_attach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<AudioAttachRequest>(body)?;
    if req.peer.is_none() {
        req.peer = q_str("peer")
            .or_else(|| q_str("peer_id"))
            .or_else(|| q_str("target"));
    }
    if req.layout.is_none() {
        req.layout = q_str("layout");
    }
    if req.sample_rate.is_none() {
        req.sample_rate = q_str("sample_rate").and_then(|s| s.parse().ok());
    }
    if req.channels.is_none() {
        req.channels = q_str("channels").and_then(|s| s.parse().ok());
    }
    // Flatten embedded spatial_position into x/y/z (body wins over query).
    if let Some(pos) = req.spatial_position.take() {
        if req.spatial_x.is_none() {
            req.spatial_x = Some(pos.x);
        }
        if req.spatial_y.is_none() {
            req.spatial_y = Some(pos.y);
        }
        if req.spatial_z.is_none() {
            req.spatial_z = Some(pos.z);
        }
    }
    if req.spatial_x.is_none() {
        req.spatial_x = q_str("x")
            .or_else(|| q_str("spatial_x"))
            .and_then(|s| s.parse().ok());
    }
    if req.spatial_y.is_none() {
        req.spatial_y = q_str("y")
            .or_else(|| q_str("spatial_y"))
            .and_then(|s| s.parse().ok());
    }
    if req.spatial_z.is_none() {
        req.spatial_z = q_str("z")
            .or_else(|| q_str("spatial_z"))
            .and_then(|s| s.parse().ok());
    }
    if req.volume_gain.is_none() {
        req.volume_gain = q_str("gain")
            .or_else(|| q_str("volume"))
            .or_else(|| q_str("volume_gain"))
            .and_then(|s| s.parse().ok());
    }
    let layout = req
        .layout
        .as_deref()
        .map(tetherly_core::AudioChannelLayout::from_str_lenient);
    match crate::apiv1::model::audio_attach(
        node,
        req.peer.as_deref().unwrap_or_default(),
        layout,
        req.sample_rate,
        req.channels,
        req.spatial_x,
        req.spatial_y,
        req.spatial_z,
        req.volume_gain,
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /audio/detach` (§165): body wins over legacy query.
pub(super) async fn post_audio_detach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let mut req = parse_body::<AudioDetachRequest>(body)?;
    if req.reason.is_none() {
        req.reason = qmap.get("reason").cloned();
    }
    match crate::apiv1::model::audio_detach(node, req.reason.as_deref()).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /locate/ring` (§165): body wins over legacy query aliases
/// (`peer`/`target`, `duration`/`duration_secs`, `override_silent`/`override`).
pub(super) async fn post_locate_ring(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<LocateRingRequest>(body)?;
    if req.peer.is_none() {
        req.peer = q_str("peer").or_else(|| q_str("target"));
    }
    if req.duration_secs.is_none() {
        req.duration_secs = q_str("duration")
            .or_else(|| q_str("duration_secs"))
            .and_then(|s| s.parse().ok());
    }
    if req.pattern.is_none() {
        req.pattern = q_str("pattern");
    }
    if req.override_silent.is_none() {
        req.override_silent = q_str("override_silent")
            .or_else(|| q_str("override"))
            .and_then(|s| s.parse().ok());
    }
    if req.message.is_none() {
        req.message = q_str("message");
    }
    let Some(peer) = req.peer.filter(|p| !p.trim().is_empty()) else {
        return Err(error(
            ErrorCode::BadRequest,
            "missing target peer (specify 'peer' or 'target')",
        ));
    };
    let pattern = match req.pattern.as_deref() {
        Some(p) => Some(p.parse::<tetherly_core::LocatePattern>().map_err(|e| {
            error(
                ErrorCode::BadRequest,
                format!("invalid locate pattern: {e}"),
            )
        })?),
        None => None,
    };
    match crate::apiv1::model::locate_ring_request(
        node,
        &peer,
        req.duration_secs,
        pattern,
        req.override_silent,
        req.message,
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /locate/stop` (§165): body wins over legacy query aliases
/// (`peer`/`target`, `id`/`request_id`).
pub(super) async fn post_locate_stop(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<LocateStopRequest>(body)?;
    if req.peer.is_none() {
        req.peer = q_str("peer").or_else(|| q_str("target"));
    }
    if req.request_id.is_none() {
        req.request_id = q_str("id").or_else(|| q_str("request_id"));
    }
    if req.reason.is_none() {
        req.reason = q_str("reason");
    }
    match crate::apiv1::model::locate_stop_request(
        node,
        req.peer.as_deref(),
        req.request_id,
        req.reason,
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /locate/policy` (§165): sparse update; body wins over legacy query
/// aliases (`override_silent`/`override`, `max_duration`, single-value
/// `group`/`tag`/`type` append).
pub(super) async fn patch_locate_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<LocatePolicyPatch>(body)?;
    if patch.enabled.is_none() {
        patch.enabled = q_str("enabled").and_then(|s| s.parse().ok());
    }
    if patch.allow_override_silent.is_none() {
        patch.allow_override_silent = q_str("allow_override_silent")
            .or_else(|| q_str("override_silent"))
            .or_else(|| q_str("override"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_duration_secs.is_none() {
        patch.max_duration_secs = q_str("max_duration_secs")
            .or_else(|| q_str("max_duration"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allowed_groups.is_none() {
        patch.allowed_groups = q_str("group")
            .filter(|g| !g.trim().is_empty())
            .map(|g| vec![g]);
    }
    if patch.allowed_tags.is_none() {
        patch.allowed_tags = q_str("tag")
            .filter(|t| !t.trim().is_empty())
            .map(|t| vec![t]);
    }
    if patch.allowed_types.is_none() {
        patch.allowed_types = q_str("type")
            .or_else(|| q_str("device_type"))
            .map(|t| vec![t]);
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.locator_policy();
    if let Some(v) = patch.enabled {
        policy.enabled = v;
    }
    if let Some(v) = patch.allow_override_silent {
        policy.allow_override_silent = v;
    }
    if let Some(v) = patch.max_duration_secs {
        policy.max_duration_secs = v.clamp(1, 60);
    }
    let from_query = !qmap.is_empty();
    if let Some(mut g) = patch.allowed_groups {
        if from_query
            && g.first()
                .is_some_and(|first| !policy.allowed_groups.contains(first))
        {
            g.append(&mut policy.allowed_groups);
            g.sort();
            g.dedup();
        }
        policy.allowed_groups = g;
    }
    if let Some(mut t) = patch.allowed_tags {
        if from_query
            && t.first()
                .is_some_and(|first| !policy.allowed_tags.contains(first))
        {
            t.append(&mut policy.allowed_tags);
            t.sort();
            t.dedup();
        }
        policy.allowed_tags = t;
    }
    if let Some(types) = &patch.allowed_types {
        let mut parsed = Vec::new();
        for t in types {
            parsed.push(
                t.parse::<crate::store::DeviceType>()
                    .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?,
            );
        }
        if from_query {
            for ty in policy.allowed_types.drain(..) {
                if !parsed.contains(&ty) {
                    parsed.push(ty);
                }
            }
        }
        policy.allowed_types = parsed;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    match crate::apiv1::model::set_locate_policy(node, policy) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /display/virtual/attach` (§165): body wins over legacy query aliases
/// (`peer`/`peer_id`/`target`, `fps`/`target_fps`).
pub(super) async fn post_display_attach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<DisplayAttachRequest>(body)?;
    if req.peer.is_none() {
        req.peer = q_str("peer")
            .or_else(|| q_str("peer_id"))
            .or_else(|| q_str("target"));
    }
    if req.edge.is_none() {
        req.edge = q_str("edge");
    }
    if req.width.is_none() {
        req.width = q_str("width").and_then(|s| s.parse().ok());
    }
    if req.height.is_none() {
        req.height = q_str("height").and_then(|s| s.parse().ok());
    }
    if req.fps.is_none() {
        req.fps = q_str("fps")
            .or_else(|| q_str("target_fps"))
            .and_then(|s| s.parse().ok());
    }
    let edge = match req.edge.as_deref() {
        Some(s) => Some(
            s.parse::<tetherly_core::DisplayEdge>()
                .map_err(|e| error(ErrorCode::BadRequest, format!("invalid edge '{s}': {e}")))?,
        ),
        None => None,
    };
    match crate::apiv1::model::display_attach(
        node,
        req.peer.as_deref().unwrap_or_default(),
        edge,
        req.width,
        req.height,
        req.fps,
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /display/virtual/detach` (§165): body wins over legacy query.
pub(super) async fn post_display_detach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let mut req = parse_body::<DisplayDetachRequest>(body)?;
    if req.reason.is_none() {
        req.reason = qmap.get("reason").cloned();
    }
    match crate::apiv1::model::display_detach(node, req.reason.as_deref()).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /display/virtual/policy` (§165): sparse update; body wins over
/// legacy query aliases (`enable`/`allow_host`/`hosting`/`allow_extend`/
/// `remote_extend`/`max_width`/`max_height`/`fps`/`timeout`, single-value
/// `group`/`tag`/`type` append).
pub(super) async fn patch_display_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<DisplayPolicyPatch>(body)?;
    if patch.enabled.is_none() {
        patch.enabled = q_str("enabled")
            .or_else(|| q_str("enable"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_hosting.is_none() {
        patch.allow_hosting = q_str("allow_hosting")
            .or_else(|| q_str("allow_host"))
            .or_else(|| q_str("hosting"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_remote_extend.is_none() {
        patch.allow_remote_extend = q_str("allow_remote_extend")
            .or_else(|| q_str("allow_extend"))
            .or_else(|| q_str("remote_extend"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_resolution_width.is_none() {
        patch.max_resolution_width = q_str("max_resolution_width")
            .or_else(|| q_str("max_width"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_resolution_height.is_none() {
        patch.max_resolution_height = q_str("max_resolution_height")
            .or_else(|| q_str("max_height"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_fps.is_none() {
        patch.max_fps = q_str("max_fps")
            .or_else(|| q_str("fps"))
            .and_then(|s| s.parse().ok());
    }
    if patch.idle_timeout_secs.is_none() {
        patch.idle_timeout_secs = q_str("idle_timeout_secs")
            .or_else(|| q_str("timeout"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allowed_groups.is_none() {
        patch.allowed_groups = q_str("group")
            .or_else(|| q_str("allowed_group"))
            .filter(|g| !g.trim().is_empty())
            .map(|g| vec![g]);
    }
    if patch.allowed_tags.is_none() {
        patch.allowed_tags = q_str("tag")
            .or_else(|| q_str("allowed_tag"))
            .filter(|t| !t.trim().is_empty())
            .map(|t| vec![t]);
    }
    if patch.allowed_types.is_none() {
        patch.allowed_types = q_str("type")
            .or_else(|| q_str("device_type"))
            .map(|t| vec![t]);
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.virtual_display_policy();
    if let Some(v) = patch.enabled {
        policy.enabled = v;
    }
    if let Some(v) = patch.allow_hosting {
        policy.allow_hosting = v;
    }
    if let Some(v) = patch.allow_remote_extend {
        policy.allow_remote_extend = v;
    }
    if let Some(v) = patch.max_resolution_width {
        policy.max_resolution_width = v;
    }
    if let Some(v) = patch.max_resolution_height {
        policy.max_resolution_height = v;
    }
    if let Some(v) = patch.max_fps {
        policy.max_fps = v;
    }
    if let Some(v) = patch.idle_timeout_secs {
        policy.idle_timeout_secs = v;
    }
    let from_query = !qmap.is_empty();
    if let Some(mut g) = patch.allowed_groups {
        if from_query
            && g.first()
                .is_some_and(|first| !policy.allowed_groups.contains(first))
        {
            g.append(&mut policy.allowed_groups);
            g.sort();
            g.dedup();
        }
        policy.allowed_groups = g;
    }
    if let Some(mut t) = patch.allowed_tags {
        if from_query
            && t.first()
                .is_some_and(|first| !policy.allowed_tags.contains(first))
        {
            t.append(&mut policy.allowed_tags);
            t.sort();
            t.dedup();
        }
        policy.allowed_tags = t;
    }
    if let Some(types) = &patch.allowed_types {
        let mut parsed = Vec::new();
        for t in types {
            parsed.push(
                t.parse::<crate::store::DeviceType>()
                    .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?,
            );
        }
        if from_query {
            for ty in policy.allowed_types.drain(..) {
                if !parsed.contains(&ty) {
                    parsed.push(ty);
                }
            }
        }
        policy.allowed_types = parsed;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    match crate::apiv1::model::set_display_policy(node, policy) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /mic/policy` (§165): sparse update; body wins over legacy query
/// aliases (`enable`/`allow_inbound`/`inbound`/`allow_capture`/`capture`/
/// `ptt`/`max_rate`/`max_duration`/`privacy`/`start_muted`/`timeout`/
/// `idle_timeout`, single-value `group`/`tag`/`type` append).
pub(super) async fn patch_mic_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<MicPolicyPatch>(body)?;
    if patch.enabled.is_none() {
        patch.enabled = q_str("enabled")
            .or_else(|| q_str("enable"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_inbound_stream.is_none() {
        patch.allow_inbound_stream = q_str("allow_inbound_stream")
            .or_else(|| q_str("allow_inbound"))
            .or_else(|| q_str("inbound"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_remote_capture.is_none() {
        patch.allow_remote_capture = q_str("allow_remote_capture")
            .or_else(|| q_str("allow_capture"))
            .or_else(|| q_str("capture"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_intercom.is_none() {
        patch.allow_intercom = q_str("allow_intercom")
            .or_else(|| q_str("intercom"))
            .or_else(|| q_str("ptt"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_sample_rate.is_none() {
        patch.max_sample_rate = q_str("max_sample_rate")
            .or_else(|| q_str("max_rate"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_session_duration_secs.is_none() {
        patch.max_session_duration_secs = q_str("max_session_duration_secs")
            .or_else(|| q_str("max_duration"))
            .and_then(|s| s.parse().ok());
    }
    if patch.enforce_privacy_indicator.is_none() {
        patch.enforce_privacy_indicator = q_str("enforce_privacy_indicator")
            .or_else(|| q_str("privacy_indicator"))
            .or_else(|| q_str("privacy"))
            .and_then(|s| s.parse().ok());
    }
    if patch.default_muted.is_none() {
        patch.default_muted = q_str("default_muted")
            .or_else(|| q_str("start_muted"))
            .and_then(|s| s.parse().ok());
    }
    if patch.idle_timeout_secs.is_none() {
        patch.idle_timeout_secs = q_str("idle_timeout_secs")
            .or_else(|| q_str("idle_timeout"))
            .or_else(|| q_str("timeout"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allowed_groups.is_none() {
        patch.allowed_groups = q_str("group")
            .or_else(|| q_str("allowed_group"))
            .filter(|g| !g.trim().is_empty())
            .map(|g| vec![g]);
    }
    if patch.allowed_tags.is_none() {
        patch.allowed_tags = q_str("tag")
            .or_else(|| q_str("allowed_tag"))
            .filter(|t| !t.trim().is_empty())
            .map(|t| vec![t]);
    }
    if patch.allowed_types.is_none() {
        patch.allowed_types = q_str("type")
            .or_else(|| q_str("device_type"))
            .map(|t| vec![t]);
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.microphone_policy();
    if let Some(v) = patch.enabled {
        policy.enabled = v;
    }
    if let Some(v) = patch.allow_inbound_stream {
        policy.allow_inbound_stream = v;
    }
    if let Some(v) = patch.allow_remote_capture {
        policy.allow_remote_capture = v;
    }
    if let Some(v) = patch.allow_intercom {
        policy.allow_intercom = v;
    }
    if let Some(v) = patch.max_sample_rate {
        policy.max_sample_rate = v;
    }
    if let Some(v) = patch.max_session_duration_secs {
        policy.max_session_duration_secs = v;
    }
    if let Some(v) = patch.enforce_privacy_indicator {
        policy.enforce_privacy_indicator = v;
    }
    if let Some(v) = patch.default_muted {
        policy.default_muted = v;
    }
    if let Some(v) = patch.idle_timeout_secs {
        policy.idle_timeout_secs = v;
    }
    let from_query = !qmap.is_empty();
    if let Some(mut g) = patch.allowed_groups {
        if from_query
            && g.first()
                .is_some_and(|first| !policy.allowed_groups.contains(first))
        {
            g.append(&mut policy.allowed_groups);
            g.sort();
            g.dedup();
        }
        policy.allowed_groups = g;
    }
    if let Some(mut t) = patch.allowed_tags {
        if from_query
            && t.first()
                .is_some_and(|first| !policy.allowed_tags.contains(first))
        {
            t.append(&mut policy.allowed_tags);
            t.sort();
            t.dedup();
        }
        policy.allowed_tags = t;
    }
    if let Some(types) = &patch.allowed_types {
        let mut parsed = Vec::new();
        for t in types {
            parsed.push(
                t.parse::<crate::store::DeviceType>()
                    .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?,
            );
        }
        if from_query {
            for ty in policy.allowed_types.drain(..) {
                if !parsed.contains(&ty) {
                    parsed.push(ty);
                }
            }
        }
        policy.allowed_types = parsed;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    match crate::apiv1::model::set_mic_policy(node, policy) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}
