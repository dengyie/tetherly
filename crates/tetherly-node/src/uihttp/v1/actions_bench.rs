// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// Check how the legacy api_action/api_bench handlers were reached from
/// dispatch to mirror their semantics in the §164 v1 handlers below.
/// `POST /action/local` (§164): register or replace one local action.
pub(super) async fn post_action_local(node: &Node, body: &[u8]) -> Handled {
    let req: LocalActionRequest = parse_body_strict(body)?;
    if req.id.trim().is_empty() {
        return Err(error(ErrorCode::BadRequest, "missing id"));
    }
    if req.command.trim().is_empty() {
        return Err(error(ErrorCode::BadRequest, "missing command"));
    }
    let def = crate::store::LocalActionDefinition {
        id: req.id,
        name: req.name,
        description: req.description,
        icon: req.icon,
        command: req.command,
        args: req.args,
        timeout_secs: req.timeout_secs.unwrap_or(10),
        enabled: req.enabled.unwrap_or(true),
    };
    match crate::apiv1::model::local_action_add(node, def) {
        Ok(rep) => Ok(json(200, &rep)),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /action/policy` (§164): sparse update, body wins over legacy query.
pub(super) async fn patch_action_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<ActionPolicyPatch>(body)?;
    if patch.mode.is_none() {
        patch.mode = q_str("mode");
    }
    if patch.max_timeout_secs.is_none() {
        patch.max_timeout_secs = q_str("max_timeout_secs")
            .or_else(|| q_str("timeout"))
            .and_then(|s| s.parse().ok());
    }
    if patch.expose_action_list.is_none() {
        patch.expose_action_list = q_str("expose_action_list")
            .or_else(|| q_str("expose"))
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

    let mut policy = node.action_policy();
    if let Some(m) = &patch.mode {
        policy.mode = m
            .parse()
            .map_err(|e: CoreError| error(ErrorCode::BadRequest, e.to_string()))?;
    }
    if let Some(t) = patch.max_timeout_secs {
        policy.max_timeout_secs = tetherly_core::ActionValidator::clamp_timeout(t);
    }
    if let Some(e) = patch.expose_action_list {
        policy.expose_action_list = e;
    }
    // Legacy query variant *adds* to the allow-lists; body replaces.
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
                    .map_err(|e| error(ErrorCode::BadRequest, e))?,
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
        &crate::apiv1::model::set_action_policy(node, policy).map_err(core_error)?,
    ))
}

/// `POST /bench/start` (§164): body or legacy query params.
pub(super) async fn post_bench_start(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let req: BenchStartRequest = if !body.iter().all(u8::is_ascii_whitespace) {
        parse_body_strict(body)?
    } else {
        let peer = qmap.get("peer").or_else(|| qmap.get("peer_id")).cloned();
        let Some(peer) = peer else {
            return Err(error(ErrorCode::BadRequest, "missing peer"));
        };
        let direction = qmap.get("direction").or_else(|| qmap.get("dir")).cloned();
        let duration_secs = qmap
            .get("duration_secs")
            .or_else(|| qmap.get("duration"))
            .and_then(|s| s.parse().ok());
        let chunk_size = qmap
            .get("chunk_size")
            .or_else(|| qmap.get("chunk"))
            .and_then(|s| s.parse().ok());
        BenchStartRequest {
            peer,
            direction: direction.unwrap_or_else(|| "push".to_string()),
            duration_secs,
            chunk_size,
        }
    };
    let direction = match req.direction.to_ascii_lowercase().as_str() {
        "pull" | "download" | "rx" | "recv" => tetherly_core::BenchDirection::Pull,
        _ => tetherly_core::BenchDirection::Push,
    };
    match node
        .bench_start(&req.peer, direction, req.duration_secs, req.chunk_size)
        .await
    {
        Ok(rep) => Ok(json(200, &crate::apiv1::model::bench_decision(rep))),
        Err(e) => Err(core_error(e)),
    }
}

/// `PATCH /bench/policy` (§164): sparse update, body wins over legacy query.
pub(super) async fn patch_bench_policy(node: &Node, query: Option<&str>, body: &[u8]) -> Handled {
    let qmap = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let q_str = |k: &str| qmap.get(k).cloned();
    let mut patch = parse_body::<BenchPolicyPatch>(body)?;
    if patch.enabled.is_none() {
        patch.enabled = q_str("enabled").and_then(|s| s.parse().ok());
    }
    if patch.allow_inbound_bench.is_none() {
        patch.allow_inbound_bench = q_str("allow_inbound_bench")
            .or_else(|| q_str("inbound"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_duration_secs.is_none() {
        patch.max_duration_secs = q_str("max_duration_secs")
            .or_else(|| q_str("duration"))
            .and_then(|s| s.parse().ok());
    }
    if patch.max_bandwidth_mbps.is_none() {
        patch.max_bandwidth_mbps = q_str("max_bandwidth_mbps")
            .or_else(|| q_str("bandwidth"))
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

    let mut policy = node.bench_policy();
    if let Some(e) = patch.enabled {
        policy.enabled = e;
    }
    if let Some(a) = patch.allow_inbound_bench {
        policy.allow_inbound_bench = a;
    }
    if let Some(d) = patch.max_duration_secs {
        policy.max_duration_secs = d;
    }
    if let Some(b) = patch.max_bandwidth_mbps {
        policy.max_bandwidth_mbps = b;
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
                    .map_err(|e| error(ErrorCode::BadRequest, e))?,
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
        &crate::apiv1::model::set_bench_policy(node, policy).map_err(core_error)?,
    ))
}
