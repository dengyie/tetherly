// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// `GET /input` (§165): input sharing status.
pub(super) async fn get_input_status(node: &Node) -> Handled {
    Ok(json(200, &crate::apiv1::model::input_status(node).await))
}

/// `GET /remote/session` (ADR-138): active embedded remote desktop session status.
pub(super) async fn get_remote_session_status(node: &Node) -> Handled {
    Ok(json(200, &node.remote_session_status_v1()))
}

/// `POST /remote/session/start` (ADR-138): start a remote desktop session.
pub(super) async fn post_remote_session_start(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body_strict::<RemoteSessionStartRequest>(body)?;
    if req.peer.trim().is_empty() {
        return Err(error(ErrorCode::BadRequest, "missing required field: peer"));
    }
    let embedded = req.embedded_viewer.unwrap_or(true);
    match node
        .remote_session_start_with_options(
            &req.peer,
            tetherly_core::RemoteSessionReason::UserInitiated,
            embedded,
            req.preset.as_deref(),
        )
        .await
    {
        Ok(_) => Ok(json(200, &node.remote_session_status_v1())),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /remote/session/stop` (ADR-138): stop the active remote desktop session.
pub(super) async fn post_remote_session_stop(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<RemoteSessionStopRequest>(body)?;
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("operator stopped");
    match node.remote_session_stop(reason).await {
        Ok(_) => Ok(json(200, &node.remote_session_status_v1())),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /remote/session/preset` (ADR-138): dynamically update encoder preset / parameters / keymap.
pub(super) async fn patch_remote_session_preset(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<RemoteSessionPresetRequest>(body)?;
    if let Some(km) = req.keymap.as_deref() {
        node.set_remote_session_keymap_override(Some(km))
            .map_err(core_error)?;
    }
    let has_encoder_fields = req.preset.is_some()
        || req.codec.is_some()
        || req.scale_pct.is_some()
        || req.fps.is_some()
        || req.bitrate_kbps.is_some()
        || req.profile.is_some()
        || req.qp_max.is_some();
    if has_encoder_fields {
        node.screen_apply_remote_preset(&req)
            .await
            .map_err(core_error)?;
    }
    Ok(json(200, &node.remote_session_status_v1()))
}

/// `POST /remote/session/input` (ADR-138): inject pointer/wheel/keyboard events into active session.
pub(super) async fn post_remote_session_input(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body_strict::<RemoteSessionInputRequest>(body)?;
    match node.remote_session_inject_input(&req.events) {
        Ok(sent) => Ok(json(200, &RemoteSessionInputReport { ok: true, sent })),
        Err(e) => Err(core_error(e)),
    }
}

/// `GET /input/trace` (§165): input-engine decision ring.
pub(super) async fn get_input_trace(node: &Node) -> Handled {
    Ok(json(200, &crate::apiv1::model::input_trace(node).await))
}

/// `POST /input/start` (§165): start input sharing (optional `peer`).
pub(super) async fn post_input_start(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<InputStartRequest>(body)?;
    match crate::apiv1::model::input_control_start(node, req.peer).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /input/stop` (§165): stop input sharing.
pub(super) async fn post_input_stop(node: &Node) -> Handled {
    match crate::apiv1::model::input_control_stop(node).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `GET /input/tunnel` (§165): tunnel session + policy status.
pub(super) async fn get_input_tunnel(node: &Node) -> Handled {
    Ok(json(
        200,
        &crate::apiv1::model::input_tunnel_status(node).await,
    ))
}

/// `POST /input/tunnel/attach` (§165): body wins over legacy query aliases
/// (`peer_id`/`target` for `peer`).
pub(super) async fn post_input_attach(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<InputAttachRequest>(body)?;
    if req.peer.is_none() {
        req.peer = q_str("peer")
            .or_else(|| q_str("peer_id"))
            .or_else(|| q_str("target"));
    }
    if req.edge.is_none() {
        req.edge = q_str("edge");
    }
    if req.x.is_none() {
        req.x = q_str("x").and_then(|s| s.parse().ok());
    }
    if req.y.is_none() {
        req.y = q_str("y").and_then(|s| s.parse().ok());
    }
    let peer = match req.peer.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => p.to_string(),
        None => return Err(error(ErrorCode::BadRequest, "missing 'peer' parameter")),
    };
    let edge = match req.edge.as_deref() {
        Some(s) => Some(
            s.parse::<tetherly_core::DisplayEdge>()
                .map_err(|e| error(ErrorCode::BadRequest, format!("invalid edge '{s}': {e}")))?,
        ),
        None => None,
    };
    match crate::apiv1::model::input_tunnel_attach(node, &peer, edge, req.x, req.y).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /input/tunnel/release` (§165): body wins over legacy query `reason`.
pub(super) async fn post_input_release(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let mut req = parse_body::<InputReleaseRequest>(body)?;
    if req.reason.is_none() {
        req.reason = qmap.get("reason").cloned();
    }
    match crate::apiv1::model::input_tunnel_release(node, req.reason.as_deref()).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /input/policy` (§165): sparse update; body wins over legacy query
/// aliases, single-value `group`/`tag`/`type` query params append.
pub(super) async fn patch_input_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<InputPolicyPatch>(body)?;
    if patch.enabled.is_none() {
        patch.enabled = q_str("enable")
            .or_else(|| q_str("enabled"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_inbound_control.is_none() {
        patch.allow_inbound_control = q_str("allow_inbound")
            .or_else(|| q_str("allow_inbound_control"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_keyboard.is_none() {
        patch.allow_keyboard = q_str("keyboard")
            .or_else(|| q_str("allow_keyboard"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_mouse.is_none() {
        patch.allow_mouse = q_str("mouse")
            .or_else(|| q_str("allow_mouse"))
            .and_then(|s| s.parse().ok());
    }
    if patch.hotkey_release_enabled.is_none() {
        patch.hotkey_release_enabled = q_str("hotkey")
            .or_else(|| q_str("hotkey_release_enabled"))
            .and_then(|s| s.parse().ok());
    }
    if patch.idle_timeout_secs.is_none() {
        patch.idle_timeout_secs = q_str("timeout")
            .or_else(|| q_str("idle_timeout_secs"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allowed_groups.is_none() {
        patch.allowed_groups = q_list(&qmap, "allowed_groups").or_else(|| {
            q_str("group")
                .or_else(|| q_str("allowed_group"))
                .map(|g| vec![g])
        });
    }
    if patch.allowed_tags.is_none() {
        patch.allowed_tags = q_list(&qmap, "allowed_tags").or_else(|| {
            q_str("tag")
                .or_else(|| q_str("allowed_tag"))
                .map(|t| vec![t])
        });
    }
    if patch.allowed_types.is_none() {
        patch.allowed_types = q_list(&qmap, "allowed_types").or_else(|| {
            q_str("type")
                .or_else(|| q_str("device_type"))
                .map(|t| vec![t])
        });
    }
    if patch.keymap.is_none() {
        patch.keymap = q_str("keymap").or_else(|| q_str("key_map"));
    }
    if patch.edge.is_none() {
        patch.edge = q_str("edge").or_else(|| q_str("screen_edge"));
    }
    if patch.wheel_speed.is_none() {
        patch.wheel_speed = q_str("wheel_speed")
            .or_else(|| q_str("scroll_speed"))
            .and_then(|s| s.parse().ok());
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.input_policy();
    if let Some(v) = patch.enabled {
        policy.enabled = v;
    }
    if let Some(v) = patch.allow_inbound_control {
        policy.allow_inbound_control = v;
    }
    if let Some(v) = patch.allow_keyboard {
        policy.allow_keyboard = v;
    }
    if let Some(v) = patch.allow_mouse {
        policy.allow_mouse = v;
    }
    if let Some(v) = patch.hotkey_release_enabled {
        policy.hotkey_release_enabled = v;
    }
    if let Some(v) = patch.idle_timeout_secs {
        policy.idle_timeout_secs = v;
    }
    let from_query = !qmap.is_empty();
    if let Some(mut g) = patch.allowed_groups {
        if from_query {
            g.append(&mut policy.allowed_groups);
            g.sort();
            g.dedup();
        }
        policy.allowed_groups = g;
    }
    if let Some(mut t) = patch.allowed_tags {
        if from_query {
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
    if let Some(km) = &patch.keymap {
        policy.keymap = if km.trim().is_empty() || km == "none" || km == "identity" || km == "off" {
            None
        } else {
            Some(km.trim().to_lowercase().replace('-', "_"))
        };
    }
    if let Some(edge_val) = &patch.edge {
        policy.edge = if edge_val.trim().is_empty() || edge_val == "none" || edge_val == "default" {
            None
        } else if let Ok(e) = edge_val
            .trim()
            .to_lowercase()
            .parse::<tetherly_core::ScreenEdge>()
        {
            Some(e.to_string())
        } else {
            return Err(error(
                ErrorCode::BadRequest,
                format!("invalid edge '{edge_val}' (left|right|top|bottom)"),
            ));
        };
    }
    if let Some(ws) = patch.wheel_speed {
        if !(ws > 0.0 && ws.is_finite() && ws <= 20.0) {
            return Err(error(
                ErrorCode::BadRequest,
                "wheel_speed must be within (0, 20]",
            ));
        }
        policy.wheel_speed = ws;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    if let Some(lm) = &patch.lock_mode {
        policy.lock_mode = crate::store::InputLockMode::parse(lm)
            .map_err(|e| error(ErrorCode::BadRequest, e))?;
    }
    if let Some(cm) = &patch.crossing_modifier {
        policy.crossing_modifier = crate::store::CrossingModifier::parse(cm)
            .map_err(|e| error(ErrorCode::BadRequest, e))?;
    }
    if let Some(fs) = patch.auto_lock_fullscreen {
        policy.auto_lock_fullscreen = fs;
    }
    match crate::apiv1::model::set_input_policy(node, policy) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `GET /input/lock`: current local screen cursor/keyboard lock status.
pub(super) async fn get_input_lock(node: &Node) -> Handled {
    Ok(json(200, &node.input_lock_status()))
}

/// `POST /input/lock`: lock, unlock, toggle, or set timed auto-unlock.
pub(super) async fn post_input_lock(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<InputLockRequest>(body)?;
    let mode = match req.mode.as_deref() {
        Some(m) => Some(
            crate::store::InputLockMode::parse(m).map_err(|e| error(ErrorCode::BadRequest, e))?,
        ),
        None => None,
    };
    let cur = node.input_lock_snapshot();
    let target_locked = if req.toggle == Some(true) {
        !cur.locked
    } else if let Some(v) = req.locked {
        v
    } else if mode.is_some() {
        cur.locked
    } else {
        true
    };
    match node.set_input_lock(target_locked, mode, req.duration_secs, false) {
        Ok(st) => Ok(json(200, &st)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /input/jump`: teleport cursor directly to a peer or cycle next peer.
pub(super) async fn post_input_jump(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body_strict::<InputJumpRequest>(body)?;
    let res = if req.next == Some(true) && req.peer.as_deref().is_none_or(|p| p.trim().is_empty()) {
        node.cycle_next_peer().await
    } else if let Some(peer) = req.peer.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        node.jump_to_peer(peer).await
    } else {
        node.cycle_next_peer().await
    };
    match res {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `GET /input/hotkeys`: current global hotkey bindings & registration diagnostics.
pub(super) async fn get_input_hotkeys(node: &Node) -> Handled {
    Ok(json(200, &node.hotkeys_config_dto()))
}

/// `PATCH /input/hotkeys`: update global hotkey bindings (`""` clears a binding).
pub(super) async fn patch_input_hotkeys(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body_strict::<HotkeysConfigPatch>(body)?;
    match node.patch_hotkeys_config(patch) {
        Ok(dto) => Ok(json(200, &dto)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /input/hotkeys/suspend`: temporarily pause global hotkey firing while recording.
pub(super) async fn post_input_hotkeys_suspend(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body::<HotkeysSuspendRequest>(body)?;
    Ok(json(200, &node.suspend_hotkeys(req.suspend_ms)))
}

/// `PATCH /input/gesture`: sparse update of the four-finger gesture map
/// (per-gesture intents + the Windows app-switch injection mode). Strict
/// JSON — a `deny_unknown_fields` patch body rejects typos outright instead
/// of silently no-oping, mirroring the other policy PATCH shapes.
pub(super) async fn patch_input_gesture(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body_strict::<GestureMapPatch>(body)?;
    match crate::apiv1::model::set_gesture_map(node, patch) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// Resolve the handoff fan-out selector from a request + legacy query
/// aliases (body wins; `all` query flag also forces selector mode).
pub(super) fn handoff_selector(
    req: &HandoffSendRequest,
    qmap: &std::collections::HashMap<String, String>,
) -> Result<Option<crate::store::TargetSelector>, UiResponse> {
    let q_bool = |k: &str| qmap.get(k).map(|s| s == "true" || s == "1");
    let q_str = |k: &str| qmap.get(k).cloned();
    let is_all =
        req.all.unwrap_or(false) || q_bool("all").unwrap_or(false) || qmap.contains_key("all");
    let tag = req.tag.clone().or_else(|| q_str("tag"));
    let group = req.group.clone().or_else(|| q_str("group"));
    let dev_type = req
        .device_type
        .clone()
        .or_else(|| q_str("device_type"))
        .or_else(|| q_str("type"));
    if is_all || tag.is_some() || group.is_some() || dev_type.is_some() {
        let peer = req.peer.clone().or_else(|| q_str("peer"));
        crate::store::TargetSelector::from_query(
            peer.as_deref(),
            tag.as_deref(),
            group.as_deref(),
            dev_type.as_deref(),
            is_all,
        )
        .map(Some)
        .map_err(|e| error(ErrorCode::BadRequest, e))
    } else {
        Ok(None)
    }
}

/// `POST /handoff/send` (§165): single peer, or selector fan-out when
/// `tag`/`group`/`device_type`/`all` present (legacy `/api/handoff/send`
/// dispatch split preserved).
pub(super) async fn post_handoff_send(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<HandoffSendRequest>(body)?;
    if req.url.is_empty() {
        if let Some(u) = q_str("url") {
            req.url = u;
        }
    }
    if req.peer.is_none() {
        req.peer = q_str("peer");
    }
    if req.title.is_none() {
        req.title = q_str("title");
    }
    if req.auto_open.is_none() {
        req.auto_open = q_str("auto_open").and_then(|s| match s.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        });
    }
    let url = req.url.trim();
    if url.is_empty() {
        return Err(error(ErrorCode::BadRequest, "url cannot be empty"));
    }
    match handoff_selector(&req, &qmap) {
        Err(resp) => Err(resp),
        Ok(Some(selector)) => match crate::apiv1::model::handoff_send_multi(
            node,
            &selector,
            url,
            req.title.as_deref(),
            req.auto_open.unwrap_or(false),
        )
        .await
        {
            Ok(rep) => Ok(json(200, &rep)),
            Err(e) => Err(core_error(e)),
        },
        Ok(None) => {
            let peer = req.peer.clone().unwrap_or_default();
            match crate::apiv1::model::handoff_send(
                node,
                &peer,
                url,
                req.title.as_deref(),
                req.auto_open.unwrap_or(false),
            )
            .await
            {
                Ok(rep) => Ok(json(200, &rep)),
                Err(e) => Err(core_error(e)),
            }
        }
    }
}

/// `POST /handoff/send/multi` (§165): mandatory selector fan-out.
pub(super) async fn post_handoff_send_multi(
    node: &Node,
    query: Option<&str>,
    body: &[u8],
) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<HandoffSendRequest>(body)?;
    if req.url.is_empty() {
        if let Some(u) = q_str("url") {
            req.url = u;
        }
    }
    if req.title.is_none() {
        req.title = q_str("title");
    }
    if req.auto_open.is_none() {
        req.auto_open = q_str("auto_open").and_then(|s| match s.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        });
    }
    let url = req.url.trim();
    if url.is_empty() {
        return Err(error(ErrorCode::BadRequest, "url cannot be empty"));
    }
    let is_all = req.all.unwrap_or(false) || qmap.contains_key("all");
    let selector = match crate::store::TargetSelector::from_query(
        req.peer.as_deref(),
        req.tag.as_deref(),
        req.group.as_deref(),
        req.device_type.as_deref(),
        is_all,
    ) {
        Ok(s) => s,
        Err(e) => return Err(error(ErrorCode::BadRequest, e)),
    };
    match crate::apiv1::model::handoff_send_multi(
        node,
        &selector,
        url,
        req.title.as_deref(),
        req.auto_open.unwrap_or(false),
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `GET /handoff/inbox` (§165): list entries with an optional status filter.
pub(super) fn get_handoff_inbox(node: &Node, query: Option<&str>) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let status_filter = qmap
        .get("status")
        .and_then(|s| s.parse::<tetherly_core::HandoffStatus>().ok());
    Ok(json(
        200,
        &crate::apiv1::model::handoff_inbox(node, status_filter),
    ))
}

/// Resolve an inbox entry id from query `id` or the JSON body (query wins).
pub(super) fn handoff_action_id(query: Option<&str>, body: &[u8]) -> Result<String, UiResponse> {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let id = qmap.get("id").cloned().or_else(|| {
        parse_body::<HandoffInboxActionRequest>(body)
            .ok()
            .and_then(|b| b.id)
    });
    match id {
        Some(id) => Ok(id),
        None => Err(error(
            ErrorCode::BadRequest,
            "missing required 'id' parameter",
        )),
    }
}

/// `POST /handoff/inbox/open` (§165): open one inbox entry.
pub(super) async fn post_handoff_inbox_open(
    node: &Node,
    query: Option<&str>,
    body: &[u8],
) -> Handled {
    let id = handoff_action_id(query, body)?;
    match crate::apiv1::model::handoff_inbox_open(node, &id) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /handoff/inbox/dismiss` (§165): dismiss one inbox entry.
pub(super) async fn post_handoff_inbox_dismiss(
    node: &Node,
    query: Option<&str>,
    body: &[u8],
) -> Handled {
    let id = handoff_action_id(query, body)?;
    match crate::apiv1::model::handoff_inbox_dismiss(node, &id) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /handoff/inbox` (§165): clear all entries.
pub(super) async fn delete_handoff_inbox(node: &Node) -> Handled {
    match crate::apiv1::model::handoff_inbox_clear(node) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /focus/state` (§165): set local focus; body wins over legacy query.
pub(super) async fn post_focus_state(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<FocusSetRequest>(body)?;
    if req.enabled.is_none() {
        req.enabled = q_str("enabled").and_then(|s| s.parse().ok());
    }
    if req.mode.is_none() {
        req.mode = q_str("mode");
    }
    if req.duration_mins.is_none() {
        req.duration_mins = q_str("duration_mins")
            .or_else(|| q_str("duration"))
            .and_then(|s| s.parse().ok());
    }
    if req.reason.is_none() {
        req.reason = q_str("reason");
    }
    if req.broadcast.is_none() {
        req.broadcast = q_str("broadcast").and_then(|s| s.parse().ok());
    }
    let mode = match &req.mode {
        Some(m) => Some(m.parse::<tetherly_core::FocusMode>().map_err(|e| {
            error(
                ErrorCode::BadRequest,
                format!("invalid focus mode '{m}': {e}"),
            )
        })?),
        None => None,
    };
    match crate::apiv1::model::set_focus_state(
        node,
        req.enabled.unwrap_or(true),
        mode,
        req.duration_mins,
        req.reason,
        req.broadcast.unwrap_or(true),
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `POST /focus/sync` (§165): request focus state from eligible peers.
pub(super) async fn post_focus_sync(node: &Node) -> Handled {
    match crate::apiv1::model::focus_sync(node).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /focus/policy` (§165): sparse update; body wins over legacy query
/// aliases (`enable`/`mirror`/`breakthrough`/`quiet_hours`/`start`/`end`,
/// single-value `group`/`tag`/`type` append); `HH:MM` folds to minutes.
pub(super) async fn patch_focus_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<FocusPolicyPatch>(body)?;
    if patch.enabled.is_none() {
        patch.enabled = q_str("enabled")
            .or_else(|| q_str("enable"))
            .and_then(|s| s.parse().ok());
    }
    if patch.default_mode.is_none() {
        patch.default_mode = q_str("default_mode").or_else(|| q_str("mode"));
    }
    if patch.mirror_inbound_focus.is_none() {
        patch.mirror_inbound_focus = q_str("mirror")
            .or_else(|| q_str("mirror_inbound_focus"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_emergency_breakthrough.is_none() {
        patch.allow_emergency_breakthrough = q_str("breakthrough")
            .or_else(|| q_str("allow_emergency_breakthrough"))
            .and_then(|s| s.parse().ok());
    }
    if patch.quiet_hours_enabled.is_none() {
        patch.quiet_hours_enabled = q_str("quiet_hours")
            .or_else(|| q_str("quiet_hours_enabled"))
            .and_then(|s| s.parse().ok());
    }
    if patch.quiet_hours_start.is_none() {
        patch.quiet_hours_start = q_str("start").or_else(|| q_str("quiet_hours_start"));
    }
    if patch.quiet_hours_end.is_none() {
        patch.quiet_hours_end = q_str("end").or_else(|| q_str("quiet_hours_end"));
    }
    let from_query = !qmap.is_empty();
    if from_query {
        if let Some(s) = q_str("start").or_else(|| q_str("quiet_hours_start")) {
            if let Some(min) = crate::uihttp::dto::parse_hh_mm(&s) {
                patch.quiet_hours_start = None;
                patch.quiet_hours_start_minute = Some(min);
            }
        }
        if let Some(e) = q_str("end").or_else(|| q_str("quiet_hours_end")) {
            if let Some(min) = crate::uihttp::dto::parse_hh_mm(&e) {
                patch.quiet_hours_end = None;
                patch.quiet_hours_end_minute = Some(min);
            }
        }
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

    let mut policy = node.focus_policy();
    if let Some(v) = patch.enabled {
        policy.enabled = v;
    }
    if let Some(m) = &patch.default_mode {
        policy.default_mode = m.parse::<tetherly_core::FocusMode>().map_err(|e| {
            error(
                ErrorCode::BadRequest,
                format!("invalid default focus mode '{m}': {e}"),
            )
        })?;
    }
    if let Some(v) = patch.mirror_inbound_focus {
        policy.mirror_inbound_focus = v;
    }
    if let Some(v) = patch.allow_emergency_breakthrough {
        policy.allow_emergency_breakthrough = v;
    }
    if let Some(v) = patch.quiet_hours_enabled {
        policy.quiet_hours_enabled = v;
    }
    if let Some(s) = &patch.quiet_hours_start {
        match crate::uihttp::dto::parse_hh_mm(s) {
            Some(min) => policy.quiet_hours_start_minute = min,
            None => {
                return Err(error(
                    ErrorCode::BadRequest,
                    "invalid quiet_hours_start format (expected HH:MM)",
                ));
            }
        }
    }
    if let Some(min) = patch.quiet_hours_start_minute {
        policy.quiet_hours_start_minute = min % 1440;
    }
    if let Some(e) = &patch.quiet_hours_end {
        match crate::uihttp::dto::parse_hh_mm(e) {
            Some(min) => policy.quiet_hours_end_minute = min,
            None => {
                return Err(error(
                    ErrorCode::BadRequest,
                    "invalid quiet_hours_end format (expected HH:MM)",
                ));
            }
        }
    }
    if let Some(min) = patch.quiet_hours_end_minute {
        policy.quiet_hours_end_minute = min % 1440;
    }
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
    match crate::apiv1::model::set_focus_policy(node, policy) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /handoff/policy` (§165): sparse update; body wins over legacy
/// query aliases (`max_entries`, single-value `group`/`tag`/`type` append).
pub(super) async fn patch_handoff_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<HandoffPolicyPatch>(body)?;
    if patch.action.is_none() {
        patch.action = q_str("action");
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
    if patch.max_inbox_entries.is_none() {
        patch.max_inbox_entries = q_str("max_inbox_entries")
            .or_else(|| q_str("max_entries"))
            .and_then(|s| s.parse().ok());
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.handoff_policy();
    if let Some(a) = &patch.action {
        policy.action = a.parse::<tetherly_core::HandoffAction>().map_err(|e| {
            error(
                ErrorCode::BadRequest,
                format!("invalid handoff action '{a}': {e}"),
            )
        })?;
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
    if let Some(m) = patch.max_inbox_entries {
        policy.max_inbox_entries = m;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    match crate::apiv1::model::set_handoff_policy(node, policy) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}
