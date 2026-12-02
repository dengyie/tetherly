// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// `GET /battery/state?peer=` (§165): local state or a peer's last broadcast.
pub(super) async fn get_battery_state(node: &Node, query: Option<&str>) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let peer = qmap
        .get("peer")
        .or_else(|| qmap.get("target"))
        .map(|s| s.as_str());
    match crate::apiv1::model::battery_state(node, peer) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /battery/state` (§165): sparse local state update; body wins over
/// the legacy query aliases (`level`/`percent`, `charging`, `source`,
/// `saver`, `health`).
pub(super) async fn patch_battery_state(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<BatteryStatePatch>(body)?;
    if patch.battery_level.is_none() {
        patch.battery_level = q_str("level")
            .or_else(|| q_str("battery_level"))
            .or_else(|| q_str("percent"))
            .and_then(|s| s.parse().ok());
    }
    if patch.is_charging.is_none() {
        patch.is_charging = q_str("charging")
            .or_else(|| q_str("is_charging"))
            .and_then(|s| s.parse().ok());
    }
    if patch.power_source.is_none() {
        patch.power_source = q_str("source")
            .or_else(|| q_str("power_source"))
            .or_else(|| q_str("source_type"));
    }
    if patch.battery_saver.is_none() {
        patch.battery_saver = q_str("saver")
            .or_else(|| q_str("battery_saver"))
            .or_else(|| q_str("low_power_mode"))
            .and_then(|s| s.parse().ok());
    }
    if patch.health_percent.is_none() {
        patch.health_percent = q_str("health")
            .or_else(|| q_str("health_percent"))
            .and_then(|s| s.parse().ok());
    }

    // Start from the current frame, apply the sparse set, let the node clamp.
    let current = match node.battery_get_state(None) {
        Ok(rep) => rep.state.unwrap_or_default(),
        Err(e) => return Err(core_error(e)),
    };
    let mut state = current;
    if let Some(lvl) = patch.battery_level {
        state.battery_level = lvl.min(100);
    }
    if let Some(chg) = patch.is_charging {
        state.is_charging = chg;
    }
    if let Some(src) = patch.power_source {
        state.power_source = src
            .parse::<tetherly_core::PowerSource>()
            .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?;
    }
    if let Some(saver) = patch.battery_saver {
        state.battery_saver = saver;
    }
    if let Some(hp) = patch.health_percent {
        state.health_percent = Some(hp.min(100));
    }
    match crate::apiv1::model::set_battery_state(node, state).await {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /battery/policy` (§165): sparse update, body wins over legacy
/// query (threshold/alert/throttle aliases + append-dedup filters).
pub(super) async fn patch_battery_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<BatteryPolicyPatch>(body)?;
    if patch.low_battery_threshold.is_none() {
        patch.low_battery_threshold = q_str("low_battery_threshold")
            .or_else(|| q_str("low_threshold"))
            .or_else(|| q_str("low"))
            .and_then(|s| s.parse().ok());
    }
    if patch.critical_battery_threshold.is_none() {
        patch.critical_battery_threshold = q_str("critical_battery_threshold")
            .or_else(|| q_str("critical_threshold"))
            .or_else(|| q_str("critical"))
            .and_then(|s| s.parse().ok());
    }
    if patch.alert_on_low_battery.is_none() {
        patch.alert_on_low_battery = q_str("alert_on_low_battery")
            .or_else(|| q_str("alert"))
            .and_then(|s| s.parse().ok());
    }
    if patch.auto_throttle_on_battery_saver.is_none() {
        patch.auto_throttle_on_battery_saver = q_str("auto_throttle_on_battery_saver")
            .or_else(|| q_str("throttle"))
            .or_else(|| q_str("auto_throttle"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allowed_groups.is_none() {
        patch.allowed_groups = q_list(&qmap, "allowed_groups").or_else(|| q_list(&qmap, "group"));
    }
    if patch.allowed_tags.is_none() {
        patch.allowed_tags = q_list(&qmap, "allowed_tags").or_else(|| q_list(&qmap, "tag"));
    }
    if patch.allowed_types.is_none() {
        patch.allowed_types = q_list(&qmap, "allowed_types").or_else(|| q_list(&qmap, "type"));
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.battery_policy();
    if let Some(v) = patch.low_battery_threshold {
        policy.low_battery_threshold = v.min(100);
    }
    if let Some(v) = patch.critical_battery_threshold {
        policy.critical_battery_threshold = v.min(100);
    }
    if let Some(v) = patch.alert_on_low_battery {
        policy.alert_on_low_battery = v;
    }
    if let Some(v) = patch.auto_throttle_on_battery_saver {
        policy.auto_throttle_on_battery_saver = v;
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
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    Ok(json(
        200,
        &crate::apiv1::model::set_battery_policy(node, policy).map_err(core_error)?,
    ))
}
/// `POST /media/command` (§165): body or legacy query; single peer or
/// selector fan-out (`all`/`tag`/`group`/`device_type`). Body wins.
pub(super) async fn post_media_command(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut req = parse_body::<MediaCommandRequest>(body)?;
    if req.peer.is_none() {
        req.peer = q_str("peer").or_else(|| q_str("target"));
    }
    if req.command.is_none() {
        req.command = q_str("command")
            .or_else(|| q_str("cmd"))
            .or_else(|| q_str("action"));
    }
    if req.volume.is_none() {
        req.volume = q_str("volume")
            .or_else(|| q_str("volume_percent"))
            .and_then(|s| s.parse().ok());
    }
    if req.offset_ms.is_none() {
        req.offset_ms = q_str("offset_ms")
            .or_else(|| q_str("offset"))
            .and_then(|s| s.parse().ok());
    }
    if req.target_player.is_none() {
        req.target_player = q_str("target_player").or_else(|| q_str("player"));
    }
    if req.tag.is_none() {
        req.tag = q_str("tag");
    }
    if req.group.is_none() {
        req.group = q_str("group");
    }
    if req.device_type.is_none() {
        req.device_type = q_str("device_type").or_else(|| q_str("type"));
    }
    if req.all.is_none() {
        req.all = q_str("all")
            .map(|s| s == "true" || s == "1")
            .or_else(|| qmap.contains_key("all").then_some(true));
    }

    let cmd_str = req
        .command
        .clone()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if cmd_str.is_empty() {
        return Err(error(
            ErrorCode::BadRequest,
            "missing required 'command' or 'action'",
        ));
    }
    let command = match cmd_str.as_str() {
        "play" => tetherly_core::MediaCommand::Play,
        "pause" => tetherly_core::MediaCommand::Pause,
        "play_pause" | "playpause" | "toggle" => tetherly_core::MediaCommand::PlayPause,
        "stop" => tetherly_core::MediaCommand::Stop,
        "next" => tetherly_core::MediaCommand::Next,
        "prev" | "previous" => tetherly_core::MediaCommand::Previous,
        "seek" => tetherly_core::MediaCommand::Seek {
            offset_ms: req.offset_ms.unwrap_or(0),
        },
        "volume" | "set_volume" => tetherly_core::MediaCommand::SetVolume {
            volume_percent: req.volume.unwrap_or(0),
        },
        "toggle_mute" | "mute" => tetherly_core::MediaCommand::ToggleMute,
        other => {
            return Err(error(
                ErrorCode::BadRequest,
                format!("unsupported media command: '{other}'"),
            ));
        }
    };
    let target_player = req.target_player.clone();

    let is_all = req.all.unwrap_or(false);
    let selector_tag = req.tag.clone().filter(|t| !t.is_empty());
    let selector_group = req.group.clone().filter(|g| !g.is_empty());
    let selector_type = req.device_type.clone().filter(|t| !t.is_empty());
    let peer = req.peer.clone().filter(|p| !p.is_empty());

    if is_all || selector_tag.is_some() || selector_group.is_some() || selector_type.is_some() {
        let selector = crate::store::TargetSelector::from_query(
            peer.as_deref(),
            selector_tag.as_deref(),
            selector_group.as_deref(),
            selector_type.as_deref(),
            is_all,
        )
        .map_err(|e| error(ErrorCode::BadRequest, e))?;
        return match crate::apiv1::model::media_command_multi(
            node,
            &selector,
            command,
            target_player,
        )
        .await
        {
            Ok(rep) => Ok(json(200, &rep)),
            Err(e) => Err(core_error(e)),
        };
    }

    match crate::apiv1::model::media_command(
        node,
        &peer.unwrap_or_default(),
        command,
        target_player,
    )
    .await
    {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `GET /media/state?peer=` (§165).
pub(super) fn get_media_state(node: &Node, query: Option<&str>) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let peer = qmap
        .get("peer")
        .or_else(|| qmap.get("target"))
        .map(String::as_str);
    match crate::apiv1::model::media_state(node, peer) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /media/state` (§165): sparse local playback update.
pub(super) fn patch_media_state(node: &Node, body: &[u8]) -> Handled {
    let patch = parse_body::<MediaStatePatch>(body)?;
    let current = match node.media_get_state(None) {
        Ok(rep) => rep.state.unwrap_or_default(),
        Err(e) => return Err(core_error(e)),
    };
    let mut state = current;
    if let Some(pid) = patch.player_id {
        state.player_id = pid;
    }
    if let Some(ref st) = patch.state {
        state.state = st
            .parse::<tetherly_core::PlaybackState>()
            .map_err(|e| error(ErrorCode::BadRequest, e))?;
    }
    if let Some(v) = patch.title {
        state.title = v;
    }
    if let Some(v) = patch.artist {
        state.artist = v;
    }
    if let Some(v) = patch.album {
        state.album = v;
    }
    if let Some(v) = patch.position_ms {
        state.position_ms = v;
    }
    if let Some(v) = patch.duration_ms {
        state.duration_ms = v;
    }
    if let Some(v) = patch.volume_percent {
        state.volume_percent = v;
    }
    if let Some(v) = patch.muted {
        state.muted = v;
    }
    if let Some(v) = patch.can_play {
        state.can_play = v;
    }
    if let Some(v) = patch.can_pause {
        state.can_pause = v;
    }
    if let Some(v) = patch.can_go_next {
        state.can_go_next = v;
    }
    if let Some(v) = patch.can_go_previous {
        state.can_go_previous = v;
    }
    if let Some(v) = patch.can_seek {
        state.can_seek = v;
    }
    match crate::apiv1::model::set_media_state(node, state) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /media/policy` (§165): sparse update, body wins over legacy query.
pub(super) async fn patch_media_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<MediaPolicyPatch>(body)?;
    if patch.mode.is_none() {
        patch.mode = q_str("mode");
    }
    if patch.allowed_groups.is_none() {
        patch.allowed_groups = q_list(&qmap, "allowed_groups").or_else(|| q_list(&qmap, "group"));
    }
    if patch.allowed_tags.is_none() {
        patch.allowed_tags = q_list(&qmap, "allowed_tags").or_else(|| q_list(&qmap, "tag"));
    }
    if patch.allowed_types.is_none() {
        patch.allowed_types = q_list(&qmap, "allowed_types").or_else(|| q_list(&qmap, "type"));
    }
    if patch.max_volume_limit.is_none() {
        patch.max_volume_limit = q_str("max_volume_limit")
            .or_else(|| q_str("max_volume"))
            .and_then(|s| s.parse().ok());
    }
    if patch.allow_seek.is_none() {
        patch.allow_seek = q_str("allow_seek").and_then(|s| s.parse().ok());
    }
    if patch.clear_filters.is_none() {
        patch.clear_filters = q_str("clear_filters").and_then(|s| s.parse().ok());
    }

    let mut policy = node.media_policy();
    if let Some(ref m) = patch.mode {
        policy.mode = m
            .parse::<tetherly_core::MediaControlMode>()
            .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?;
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
    if let Some(v) = patch.max_volume_limit {
        policy.max_volume_limit = v.min(100);
    }
    if let Some(v) = patch.allow_seek {
        policy.allow_seek = v;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    Ok(json(
        200,
        &crate::apiv1::model::set_media_policy(node, policy).map_err(core_error)?,
    ))
}

/// `POST /ancs/connect` (§165): trigger ANCS subscription.
pub(super) async fn post_ancs_connect(node: &Node) -> Handled {
    match crate::apiv1::model::ancs_connect(node) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(error(ErrorCode::BadRequest, e.to_string())),
    }
}

/// `POST /ancs/allow` (§165): add one open-rule (`app_id` required, `url`
/// defaults to empty per the contract).
pub(super) async fn post_ancs_allow(node: &Node, body: &[u8]) -> Handled {
    let req = parse_body_strict::<AncsAllowRequest>(body)?;
    match crate::apiv1::model::ancs_allow(node, req) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(error(ErrorCode::BadRequest, e.to_string())),
    }
}

/// `DELETE /ancs/allow` (§165): remove one open-rule; query `app_id` wins
/// over the JSON body (legacy append semantics preserved).
pub(super) async fn delete_ancs_allow(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let app_id = qmap
        .get("app_id")
        .cloned()
        .or_else(|| {
            parse_body::<AncsRemoveRequest>(body)
                .ok()
                .and_then(|b| b.app_id)
        })
        .filter(|s| !s.trim().is_empty());
    match app_id {
        Some(app_id) => Ok(json(
            200,
            &crate::apiv1::model::ancs_remove_rule(node, &app_id),
        )),
        None => Err(error(
            ErrorCode::BadRequest,
            "missing required 'app_id' in query or body",
        )),
    }
}
