// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// `PATCH /settings`: applies general config writes and the auto-accept
/// master toggle, then returns the full settings resource.
pub(super) fn patch_settings(node: &Node, body: &[u8]) -> Handled {
    let patch: SettingsPatch = parse_body(body)?;
    if patch.is_empty() {
        return Err(error(ErrorCode::BadRequest, "patch sets no field"));
    }
    if let Some(owner) = patch.tray_owner {
        let (owner, changed) = node.set_tray_owner(owner).map_err(core_error)?;
        if changed {
            // §6.3: fold the claim into the built-in tray's visibility.
            crate::platform::tray::tray_set_visible(owner == tetherly_api::TrayOwner::Daemon);
        }
    }
    if patch.name.is_some() || patch.advertise.is_some() || patch.reconnect.is_some() {
        node.update_config(patch.name.as_deref(), patch.advertise, patch.reconnect)
            .map_err(core_error)?;
    }
    if let Some(enabled) = patch.auto_accept {
        let mut policy = node.auto_accept_policy();
        policy.enabled = enabled;
        node.set_auto_accept_policy(policy).map_err(core_error)?;
    }
    Ok(json(200, &crate::apiv1::model::settings(node)))
}

/// `PATCH /link/heartbeat`: dynamic keepalive interval/deadline (§152).
pub(super) fn patch_heartbeat(node: &Node, body: &[u8]) -> Handled {
    let patch: HeartbeatPatch = parse_body(body)?;
    if patch.is_empty() {
        return Err(error(ErrorCode::BadRequest, "patch sets no field"));
    }
    let cfg = node
        .update_heartbeat_config(patch.interval_secs, patch.deadline_secs)
        .map_err(core_error)?;
    Ok(json(
        200,
        &tetherly_api::HeartbeatConfig {
            interval_secs: cfg.interval_secs,
            deadline_secs: cfg.deadline_secs,
        },
    ))
}

pub(super) fn patch_device(node: &Node, id: &str, body: &[u8]) -> Handled {
    let patch: DevicePatch = parse_body(body)?;
    if patch.is_empty() {
        return Err(error(ErrorCode::BadRequest, "patch sets no field"));
    }
    let device_id = node.resolve_peer(id).map_err(core_error)?;
    let id = device_id.to_string();
    if let Some(alias) = &patch.alias {
        if alias.trim().is_empty() {
            node.clear_peer_alias(&device_id).map_err(core_error)?;
        } else {
            node.set_peer_alias(&device_id, alias).map_err(core_error)?;
        }
    }
    if let Some(tags) = patch.tags {
        node.update_peer_profile(&id, None, Some(tags), None, None)
            .map_err(core_error)?;
    }
    Ok(device_json(node, &id))
}

pub(super) async fn forget_device(node: &Node, id: &str) -> Handled {
    let device_id = node.resolve_peer(id).map_err(core_error)?;
    if node.unpair(&device_id).await {
        Ok(no_content())
    } else {
        Err(error(ErrorCode::NotFound, format!("not paired: {id}")))
    }
}

pub(super) async fn connect_device(node: &Node, id: &str, body: &[u8]) -> Handled {
    let req: ConnectRequest = parse_body(body)?;
    let id = resolve(node, id)?;
    node.connect_peer(&id, req.addr.as_deref())
        .await
        .map_err(core_error)?;
    Ok(device_json(node, &id))
}

/// `POST /devices/{id}/disconnect`: tear down an active session. The
/// legacy PeerDisconnectReport distinctions (already_disconnected, session
/// names) fold into the Device row (§151): `online` after the call is the
/// answer, `name`/`alias` carry the display identity.
pub(super) async fn disconnect_device(node: &Node, id: &str) -> Handled {
    node.disconnect_peer(id).await.map_err(core_error)?;
    Ok(device_json(node, id))
}

/// `POST /devices/{id}/ping`: one on-demand RTT probe over the Noise
/// session (§152). The id must resolve; the "single connected peer"
/// auto-target of the legacy endpoint is a CLI-side concern now.
pub(super) async fn ping_device(node: &Node, id: &str) -> Handled {
    let device_id = node.resolve_peer(id).map_err(core_error)?;
    let rep = node.ping_peer(&device_id).await.map_err(core_error)?;
    Ok(json(
        200,
        &tetherly_api::DevicePingReport {
            device_id: rep.device_id,
            rtt_ms: rep.rtt_ms,
            path: rep.path,
            addr: rep.addr,
        },
    ))
}

/// `POST /devices/{id}/probe`: an on-demand multi-ping over the Noise
/// session (§152). Defaults match the legacy endpoint (count 5, 100 ms).
pub(super) async fn probe_device(node: &Node, id: &str, body: &[u8]) -> Handled {
    let req: LinkProbeRequest = parse_body(body)?;
    node.resolve_peer(id).map_err(core_error)?;
    let rep = node
        .probe_peer_link(
            id,
            req.count.unwrap_or(5) as usize,
            req.interval_ms.unwrap_or(100),
        )
        .await
        .map_err(core_error)?;
    Ok(json(
        200,
        &tetherly_api::LinkProbeReport {
            device_id: rep.peer,
            count: rep.count as u64,
            sent_count: rep.sent as u64,
            recv_count: rep.received as u64,
            min_rtt_ms: rep.min_rtt_ms,
            max_rtt_ms: rep.max_rtt_ms,
            avg_rtt_ms: rep.avg_rtt_ms,
            jitter_ms: rep.jitter_ms,
            packet_loss_rate: rep.packet_loss_rate,
            samples_ms: rep.samples,
            grade: rep.grade.as_str().to_string(),
        },
    ))
}

pub(super) async fn block_device(node: &Node, id: &str, body: &[u8]) -> Handled {
    let req: BlockRequest = parse_body(body)?;
    let id = resolve(node, id)?;
    node.block_peer(&id, req.reason.as_deref())
        .await
        .map_err(core_error)?;
    Ok(device_json(node, &id))
}

pub(super) async fn unblock_device(node: &Node, id: &str) -> Handled {
    let id = resolve(node, id)?;
    node.unblock_peer(&id).await.map_err(core_error)?;
    Ok(device_json(node, &id))
}

fn percent_encode_query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn pair_addr_rank(addr: &str) -> (u8, String) {
    match addr.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            let [a, b, c, _] = v4.octets();
            if a == 10 && b == 144 && c == 144 {
                // EasyTier overlay subnet ranks second behind physical LAN RFC1918.
                (1, addr.to_string())
            } else if v4.is_private() {
                (0, addr.to_string())
            } else {
                (2, addr.to_string())
            }
        }
        Ok(std::net::IpAddr::V6(_)) => (3, addr.to_string()),
        Err(_) => (4, addr.to_string()),
    }
}

fn sort_and_dedup_pair_addrs(addrs: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(addrs.len());
    for raw in addrs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out.sort_by_key(|a| pair_addr_rank(a));
    out
}

/// Build a `tetherly://pair?...` QR pairing URI aligned with
/// `crates/tetherly-android/src/qr.rs`.
#[cfg(test)]
pub(crate) fn build_pair_uri(addrs: &[String], port: u16, pin: &str, name: &str) -> String {
    build_pair_uri_with_relay(addrs, port, pin, name, None)
}

pub(crate) fn build_pair_uri_with_relay(
    addrs: &[String],
    port: u16,
    pin: &str,
    name: &str,
    relay: Option<(&str, &str, Option<&str>)>,
) -> String {
    let sorted = sort_and_dedup_pair_addrs(addrs);
    let csv = sorted.join(",");
    let enc_pin = percent_encode_query_value(pin);
    let enc_name = percent_encode_query_value(name);
    let mut uri = format!("tetherly://pair?addrs={csv}&port={port}&pin={enc_pin}&name={enc_name}");
    if let Some((relay_addr, device_id, relay_token)) = relay {
        let enc_relay = percent_encode_query_value(relay_addr);
        let enc_dev = percent_encode_query_value(device_id);
        uri.push_str(&format!("&relay={enc_relay}&device_id={enc_dev}"));
        if let Some(tok) = relay_token.map(str::trim).filter(|s| !s.is_empty()) {
            let enc_tok = percent_encode_query_value(tok);
            uri.push_str(&format!("&relay_token={enc_tok}"));
        }
    }
    uri
}

pub(super) fn pin_grant(node: &Node) -> Option<PinGrant> {
    let r = node.pin_report();
    match (r.active, r.pin) {
        (true, Some(pin)) => {
            let raw_addrs: Vec<String> = crate::lan::lan_ips()
                .into_iter()
                .filter(|ip| !ip.is_loopback())
                .map(|ip| ip.to_string())
                .collect();
            let addrs = sort_and_dedup_pair_addrs(&raw_addrs);
            let port = node.control_port();
            let relay_cfg = node.relay_config();
            let relay_addr = if relay_cfg.enabled {
                relay_cfg
                    .addr
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            } else {
                None
            };
            let device_id = relay_addr
                .as_ref()
                .map(|_| node.identity().device_id().to_string());
            let relay_token = relay_cfg
                .token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let relay_tuple = relay_addr
                .as_deref()
                .zip(device_id.as_deref())
                .map(|(a, d)| (a, d, relay_token));
            let pair_uri = if addrs.is_empty() && relay_tuple.is_none() {
                None
            } else {
                Some(build_pair_uri_with_relay(
                    &addrs,
                    port,
                    &pin,
                    &node.name(),
                    relay_tuple,
                ))
            };
            Some(PinGrant {
                pin,
                expires_in_secs: r.expires_in_secs,
                pair_uri,
                addrs: Some(addrs),
                port: Some(port),
                relay_addr,
                device_id,
            })
        }
        _ => None,
    }
}

pub(super) fn get_relay(node: &Node) -> UiResponse {
    json(200, &node.relay_status_v1())
}

pub(super) fn patch_relay(node: &Node, body: &[u8]) -> Handled {
    let patch: RelayConfigPatch = parse_body(body)?;
    if patch.is_empty() {
        return Err(error(ErrorCode::BadRequest, "patch sets no field"));
    }
    let status = node.set_relay_config(patch).map_err(core_error)?;
    Ok(json(200, &status))
}

pub(super) fn get_pin(node: &Node) -> UiResponse {
    match pin_grant(node) {
        Some(g) => json(200, &g),
        None => error(ErrorCode::NotFound, "no active pairing PIN"),
    }
}

/// `POST /pairing/pin/rotate`: a fresh PIN, replacing any active one.
pub(super) fn rotate_pin(node: &Node) -> Handled {
    node.generate_pin().map_err(core_error)?;
    pin_grant(node)
        .map(|g| json(201, &g))
        .ok_or_else(|| error(ErrorCode::Internal, "PIN not active after generation"))
}

/// `POST /pairing/dial`: dial one target by direct address or discovered
/// name/id with an optional one-shot pairing PIN (without mutating or
/// consuming the node's armed inbound pairing PIN). §154 folds the legacy
/// `/api/dial` reply (`{ok, addr}`) into the DialReport contract.
pub(super) async fn dial_peer(node: &Node, body: &[u8]) -> Handled {
    let req: DialRequest = parse_body(body)?;
    let pin: Option<[u8; 8]> = req
        .pin
        .as_deref()
        .map(tetherly_core::pin::parse_pin)
        .transpose()
        .map_err(|e| error(ErrorCode::BadRequest, format!("bad pin: {e}")))?;
    let target = req
        .addr
        .as_deref()
        .or(req.peer.as_deref())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| error(ErrorCode::BadRequest, "missing addr or peer"))?;
    let resolved = node
        .dial_peer_with_pin(target, pin)
        .await
        .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?;
    Ok(json(
        200,
        &DialReport {
            ok: true,
            addr: resolved.to_string(),
        },
    ))
}

/// `GET /profiles/{id}` — one peer's profile; 404 with the legacy wording
/// when the target cannot be resolved.
pub(super) fn profile_json(node: &Node, target: &str) -> Handled {
    match node.resolve_peer(target.trim()) {
        Ok(id) => Ok(json(200, &profile_of(node, &id))),
        Err(CoreError::PeerNotFound(e)) => {
            Err(error(ErrorCode::NotFound, format!("peer not found: {e}")))
        }
        Err(e) => Err(error(ErrorCode::BadRequest, e.to_string())),
    }
}

/// One parsed query-param value from the profiles filter set.
pub(super) fn profile_filter(query: Option<&str>, key: &str) -> Option<String> {
    query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default()
        .get(key)
        .cloned()
}

/// `Patch<T>` -> the runtime's `Option<Option<String>>` update shape:
/// `Leave` -> `None` (untouched), `Set` -> `Some(Some)`, `Clear` -> `Some(None)`.
pub(super) fn patch_owned(p: &Patch<String>) -> Option<Option<String>> {
    match p {
        Patch::Leave => None,
        Patch::Set(s) => Some(Some(s.clone())),
        Patch::Clear => Some(None),
    }
}

pub(super) fn profile_of(node: &Node, id: &tetherly_core::DeviceId) -> PeerProfileDto {
    let p = node.peer_profile(id);
    PeerProfileDto {
        device_id: p.device_id,
        device_type: p.device_type.as_str().to_string(),
        tags: p.tags,
        group: p.group,
        notes: p.notes,
        updated_ms: p.updated_ms,
    }
}

/// `PATCH /profiles/{id}` — applies the three-state patch and returns the
/// post-patch profile (§151 readback fold).
pub(super) fn patch_profile(node: &Node, target: &str, body: &[u8]) -> Handled {
    let patch: PeerProfilePatch = parse_body(body)?;
    if patch.is_empty() {
        return Err(error(ErrorCode::BadRequest, "patch sets no field"));
    }
    let device_type = match patch.device_type.as_deref() {
        Some(s) => Some(
            s.parse::<crate::store::DeviceType>()
                .map_err(|e| error(ErrorCode::BadRequest, e))?,
        ),
        None => None,
    };
    let group = patch_owned(&patch.group);
    let notes = patch_owned(&patch.notes);
    let rep = node
        .update_peer_profile(target, device_type, patch.tags, group, notes)
        .map_err(profile_error)?;
    Ok(json(
        200,
        &PeerProfileUpdated {
            device_id: rep.device_id,
            profile: profile_dto_of(rep.profile),
        },
    ))
}

pub(super) fn profile_dto_of(p: crate::store::PeerProfile) -> PeerProfileDto {
    PeerProfileDto {
        device_id: p.device_id,
        device_type: p.device_type.as_str().to_string(),
        tags: p.tags,
        group: p.group,
        notes: p.notes,
        updated_ms: p.updated_ms,
    }
}

pub(super) fn profile_error(e: CoreError) -> UiResponse {
    match e {
        CoreError::PeerNotFound(_) => error(ErrorCode::NotFound, e.to_string()),
        _ => error(ErrorCode::BadRequest, e.to_string()),
    }
}

/// `PATCH /caps` — enable/disable local feature flags; empty patch is the
/// legacy "no capability changes specified" 400.
pub(super) async fn patch_caps(node: &Node, body: &[u8]) -> Handled {
    let patch: CapsUpdate = parse_body(body)?;
    if patch.enable.is_empty() && patch.disable.is_empty() {
        return Err(error(
            ErrorCode::BadRequest,
            "no capability changes specified",
        ));
    }
    node.update_local_caps(&patch.enable, &patch.disable)
        .await
        .map_err(|e| error(ErrorCode::BadRequest, e.to_string()))?;
    Ok(json(200, &crate::apiv1::model::local_caps(node)))
}

/// `GET /devices/{id}/caps` — one peer's capability profile; 404 mirrors the
/// legacy resolve failure.
pub(super) fn peer_caps_json(node: &Node, target: &str) -> Handled {
    match crate::apiv1::model::peer_caps(node, target) {
        Ok(c) => Ok(json(200, &c)),
        Err(CoreError::PeerNotFound(e)) => {
            Err(error(ErrorCode::NotFound, format!("peer not found: {e}")))
        }
        Err(e) => Err(error(ErrorCode::BadRequest, e.to_string())),
    }
}

// ---- §156b: topology handlers ----

fn parse_display_edge(field: &str, raw: &str) -> Result<tetherly_core::DisplayEdge, UiResponse> {
    raw.trim()
        .to_ascii_lowercase()
        .parse::<tetherly_core::DisplayEdge>()
        .map_err(|e| {
            error(
                ErrorCode::BadRequest,
                format!("invalid {field} '{raw}': {e}"),
            )
        })
}

/// `POST /topology/links` — attach a peer to a local display edge. Edge names
/// parse case-insensitively (same FromStr as the legacy body path).
pub(super) async fn post_topology_link(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::TopologyLinkRequest = parse_body(body)?;
    let edge = parse_display_edge("edge", &req.edge)?;
    let peer = req.peer.trim().to_string();
    if peer.is_empty() {
        return Err(error(ErrorCode::BadRequest, "missing 'peer' parameter"));
    }
    let peer_edge = req
        .peer_edge
        .as_deref()
        .map(|s| parse_display_edge("peer_edge", s))
        .transpose()?;
    let rep = node
        .topology_link_neighbor_with_options(
            edge,
            &peer,
            peer_edge,
            req.offset,
            req.replace_other_edges,
        )
        .await
        .map_err(core_error)?;
    Ok(json(
        200,
        &tetherly_api::TopologyLinkReport {
            edge: rep.edge.as_str().to_string(),
            peer_id: rep.peer_id,
            peer_edge: rep.peer_edge.as_str().to_string(),
            offset: rep.offset,
            conflict: rep.conflict,
        },
    ))
}

/// `PUT /topology/layout` — atomically replace all local display edges.
pub(super) async fn put_topology_layout(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::TopologyLayoutPutRequest = parse_body(body)?;
    let mut specs = Vec::with_capacity(req.edges.len());
    for entry in req.edges {
        let edge = parse_display_edge("edge", &entry.edge)?;
        let peer = entry.peer.trim().to_string();
        if peer.is_empty() {
            return Err(error(ErrorCode::BadRequest, "missing 'peer' parameter"));
        }
        let peer_edge = entry
            .peer_edge
            .as_deref()
            .map(|s| parse_display_edge("peer_edge", s))
            .transpose()?;
        specs.push((edge, peer, peer_edge, entry.offset));
    }
    let rep = node
        .topology_replace_neighbors(specs)
        .await
        .map_err(core_error)?;
    Ok(json(
        200,
        &tetherly_api::TopologyLayoutPutReport {
            ok: rep.ok,
            neighbors_count: rep.neighbors_count,
            conflicts: rep.conflicts,
            message: rep.message,
        },
    ))
}

/// `POST /topology/unlinks` — detach a local display edge.
pub(super) async fn post_topology_unlink(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::TopologyUnlinkRequest = parse_body(body)?;
    let edge = parse_display_edge("edge", &req.edge)?;
    let rep = node
        .topology_unlink_neighbor(edge)
        .await
        .map_err(core_error)?;
    Ok(json(
        200,
        &tetherly_api::TopologyUnlinkReport {
            edge: rep.edge.as_str().to_string(),
        },
    ))
}

/// `POST /topology/sync` — dispatch sync requests + broadcast local state
/// (legacy `ok`/`message`/duplicate `broadcast_count` folded).
pub(super) async fn post_topology_sync(node: &Node) -> Handled {
    let sync_res = node.topology_request_sync().await;
    let bc_res = node.topology_broadcast_state().await;
    match (sync_res, bc_res) {
        (Ok(sent), Ok(bc)) => Ok(json(
            200,
            &tetherly_api::TopologySyncReport {
                sync_requests_sent: sent as u64,
                broadcasts_sent: bc as u64,
            },
        )),
        (Err(e), _) | (_, Err(e)) => Err(core_error(e)),
    }
}

/// `PATCH /topology/config` — sparse crossing-geometry update; every absent
/// key keeps its current value (§4.2 sparse PATCH).
pub(super) async fn patch_topology_config(node: &Node, body: &[u8]) -> Handled {
    let patch: tetherly_api::TopologyConfigPatch = parse_body(body)?;
    let rep = node
        .topology_update_config(
            patch.resistance_px,
            patch.delay_ms,
            patch.corner_lock_size_px,
            patch.wrap_around,
            patch.width,
            patch.height,
            patch.scale_factor,
            patch.redundancy_band_px,
            patch.slow_dwell_ms,
            patch.fast_push_delta_px,
            patch.entry_return_grace_ms,
            patch.remote_speed_percent,
            patch.display_auto,
        )
        .await
        .map_err(core_error)?;
    Ok(json(
        200,
        &tetherly_api::TopologyConfigReport {
            display: crate::apiv1::model::display_rect(rep.display),
            config: crate::apiv1::model::crossing(rep.config),
        },
    ))
}

/// `PATCH /topology/policy` — sparse governance-policy update; the legacy
/// query-parameter variant is folded away (body-only, same as §4.2).
pub(super) fn patch_topology_policy(node: &Node, body: &[u8]) -> Handled {
    let patch: tetherly_api::TopologyPolicyPatch = parse_body(body)?;
    let mut policy = node.topology_policy();
    if let Some(v) = patch.enabled {
        policy.enabled = v;
    }
    if let Some(v) = patch.allow_inbound_control {
        policy.allow_inbound_control = v;
    }
    if let Some(v) = patch.auto_link_paired_peers {
        policy.auto_link_paired_peers = v;
    }
    if let Some(v) = patch.allowed_groups {
        policy.allowed_groups = v;
    }
    if let Some(v) = patch.allowed_tags {
        policy.allowed_tags = v;
    }
    if let Some(types) = patch.allowed_types {
        let mut dtypes = Vec::new();
        for t in &types {
            match t.parse::<crate::store::DeviceType>() {
                Ok(dt) => dtypes.push(dt),
                Err(e) => {
                    return Err(error(
                        ErrorCode::BadRequest,
                        format!("invalid device type '{t}': {e}"),
                    ));
                }
            }
        }
        policy.allowed_types = dtypes;
    }
    if patch.clear_filters == Some(true) {
        policy.allowed_groups.clear();
        policy.allowed_tags.clear();
        policy.allowed_types.clear();
    }
    node.set_topology_policy(policy).map_err(core_error)?;
    Ok(json(200, &crate::apiv1::model::topology_policy(node)))
}

// ---- §160: discovery / daemon lifecycle handlers ----

/// `POST /system/shutdown` — schedule the daemon's own exit (Admin tier,
/// mirroring the legacy `/api/daemon/shutdown` graceful path: the response
/// is written first, the shutdown fires 50 ms later).
pub(super) fn post_system_shutdown(node: &Node) -> UiResponse {
    let n = node.clone_handle();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        n.shutdown();
    });
    json(
        200,
        &tetherly_api::DaemonShutdownReport {
            status: "shutting_down".to_string(),
        },
    )
}

/// `POST /system/restart` — hot-replace the daemon binary (Admin tier; the
/// legacy `ok: true`/`message` fields fold away, the action/pid/timestamp
/// triple is the contract). Replacement path failures map through
/// `core_error`-style classes: bad path → 400, in-progress → 409.
pub(super) async fn post_system_restart(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::DaemonRestartRequest = parse_body(body)?;
    let node_bg = node.clone_handle();
    let replacement = req.replacement_path;
    let delay_ms = req.delay_ms;
    let res = tokio::task::spawn_blocking(move || {
        node_bg.restart_daemon(replacement.as_deref(), delay_ms)
    })
    .await
    .map_err(|e| error(ErrorCode::Internal, format!("restart worker panicked: {e}")))?;
    match res {
        Ok(rep) => Ok(json(
            200,
            &tetherly_api::DaemonRestartReport {
                action: rep.action,
                old_pid: rep.old_pid,
                new_pid: rep.new_pid,
                timestamp_ms: rep.timestamp_ms,
            },
        )),
        Err(e) if e.contains("not found") || e.contains("must be placed inside") => {
            Err(error(ErrorCode::BadRequest, e))
        }
        Err(e) if e.contains("already in progress") => Err(error(ErrorCode::Conflict, e)),
        Err(e) => Err(error(ErrorCode::Internal, e)),
    }
}

pub(super) fn patch_system_update(node: &Node, body: &[u8]) -> Handled {
    let patch: tetherly_api::UpdateConfigPatch = parse_body(body)?;
    node.set_update_config(patch)
        .map(|s| json(200, &s))
        .map_err(core_error)
}

pub(super) async fn post_system_update_check(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::UpdateCheckRequest = parse_body(body)?;
    match node.check_for_update(req.tag.as_deref()).await {
        Ok(st) => Ok(json(200, &st)),
        Err(e) if e.contains("invalid release tag") => Err(error(ErrorCode::BadRequest, e)),
        Err(e) if e.contains("not found") => Err(error(ErrorCode::NotFound, e)),
        Err(e) => Err(error(ErrorCode::Unavailable, e)),
    }
}

pub(super) fn post_system_update_apply(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::UpdateApplyRequest = parse_body(body)?;
    match node.start_update_apply(req) {
        Ok(st) => Ok(json(200, &st)),
        Err(CoreError::InvalidConfig(msg)) if msg.contains("already in progress") => {
            Err(error(ErrorCode::Conflict, msg))
        }
        Err(e) => Err(core_error(e)),
    }
}

// ---- §156b: routes / network handlers ----

/// `POST /routes` — pin a peer to a physical socket address.
pub(super) fn post_route(node: &Node, body: &[u8]) -> Handled {
    let req: tetherly_api::RouteSetRequest = parse_body(body)?;
    if req.peer.trim().is_empty() {
        return Err(error(ErrorCode::BadRequest, "peer must be specified"));
    }
    if req.addr.trim().is_empty() {
        return Err(error(ErrorCode::BadRequest, "addr must be specified"));
    }
    match node.add_route(&req.peer, &req.addr) {
        Ok(rep) => Ok(json(
            200,
            &tetherly_api::RouteMutateReport {
                device_id: rep.device_id,
                addr: rep.addr,
                action: rep.action,
            },
        )),
        Err(e) => Err(core_error(e)),
    }
}

/// `DELETE /routes?peer=` — unpin a peer's physical route; 404 mirrors the
/// legacy resolve failure (§4.2 query style, body variant folded away).
pub(super) fn delete_route(node: &Node, query: Option<&str>) -> Handled {
    let params = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let peer = params
        .get("peer")
        .or_else(|| params.get("device_id"))
        .cloned()
        .unwrap_or_default();
    if peer.trim().is_empty() {
        return Err(error(
            ErrorCode::BadRequest,
            "peer must be specified via query",
        ));
    }
    match node.remove_route(&peer) {
        Ok(rep) => Ok(json(
            200,
            &tetherly_api::RouteMutateReport {
                device_id: rep.device_id,
                addr: rep.addr,
                action: rep.action,
            },
        )),
        Err(e) => Err(core_error(e)),
    }
}

pub(super) async fn log_tail(query: Option<&str>) -> Handled {
    let params = query
        .map(crate::uihttp::parse_query_map)
        .unwrap_or_default();
    let lines = match params.get("tail").or_else(|| params.get("lines")) {
        None => 200,
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| error(ErrorCode::BadRequest, "tail must be a line count"))?,
    };
    let min_level = match params.get("level") {
        None => None,
        Some(l) => Some(crate::logging::parse_level(l).ok_or_else(|| {
            error(
                ErrorCode::BadRequest,
                "level must be error|warn|info|debug|trace",
            )
        })?),
    };
    let q = crate::logging::TailQuery {
        lines,
        grep: params.get("grep").filter(|g| !g.is_empty()).cloned(),
        min_level,
    };
    let path = crate::logging::log_path()
        .ok_or_else(|| error(ErrorCode::Unavailable, "file logging not active"))?
        .to_path_buf();
    match tokio::task::spawn_blocking(move || crate::logging::tail(&path, &q)).await {
        Ok(Ok(lines)) => Ok(json(200, &LogTail { lines })),
        Ok(Err(e)) => Err(error(ErrorCode::Internal, format!("read log: {e}"))),
        Err(_) => Err(error(ErrorCode::Internal, "tail task failed")),
    }
}

pub(super) fn log_level(body: &[u8]) -> Handled {
    let req: LogLevelRequest = parse_body(body)?;
    if !req.reset && req.filter.is_none() {
        return Err(error(
            ErrorCode::BadRequest,
            "body must set \"filter\" or \"reset\": true",
        ));
    }
    let ctl = crate::logging::control()
        .ok_or_else(|| error(ErrorCode::Unavailable, "logging control not active"))?;
    let result = match req.filter.as_deref() {
        Some(spec) if !req.reset => crate::logging::set_filter_with_revert(
            ctl,
            spec,
            req.revert_after_secs
                .filter(|s| *s > 0)
                .map(std::time::Duration::from_secs),
            crate::uihttp::node_clock_ms(),
        ),
        _ => ctl.reset().map(|_| ()),
    };
    result.map_err(|e| error(ErrorCode::BadRequest, e))?;
    let s = crate::logging::status();
    Ok(json(
        200,
        &LogLevel {
            filter: s.filter,
            baseline: s.baseline_filter,
            revert_at_ms: s.revert_at_ms,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_pair_uri_sorts_dedups_and_percent_encodes() {
        let addrs = vec![
            "2001:db8::1".to_string(),
            "100.64.0.9".to_string(),
            "10.144.144.10".to_string(),
            "192.168.1.50".to_string(),
            "10.144.144.10".to_string(),
            "10.0.0.5".to_string(),
            "172.16.0.2".to_string(),
            "192.168.1.50".to_string(),
        ];
        let uri = build_pair_uri(&addrs, 45717, "84920193", "Mango's 电脑/A");
        assert_eq!(
            uri,
            "tetherly://pair?addrs=10.0.0.5,172.16.0.2,192.168.1.50,10.144.144.10,100.64.0.9,2001:db8::1&port=45717&pin=84920193&name=Mango%27s%20%E7%94%B5%E8%84%91%2FA"
        );
    }

    #[test]
    fn build_pair_uri_appends_relay_and_optional_token() {
        let addrs = vec!["192.168.1.50".to_string()];
        let without_tok = build_pair_uri_with_relay(
            &addrs,
            45717,
            "12345678",
            "Desk",
            Some(("relay.example.com:45721", "tdev_abc", None)),
        );
        assert_eq!(
            without_tok,
            "tetherly://pair?addrs=192.168.1.50&port=45717&pin=12345678&name=Desk&relay=relay.example.com%3A45721&device_id=tdev_abc"
        );

        let with_tok = build_pair_uri_with_relay(
            &[],
            45717,
            "12345678",
            "Desk",
            Some(("relay.example.com:45721", "tdev_abc", Some("tok+1/2"))),
        );
        assert_eq!(
            with_tok,
            "tetherly://pair?addrs=&port=45717&pin=12345678&name=Desk&relay=relay.example.com%3A45721&device_id=tdev_abc&relay_token=tok%2B1%2F2"
        );

        let tls = build_pair_uri_with_relay(
            &[],
            45717,
            "12345678",
            "Desk",
            Some(("relay+tls://relay.example.com:45722", "tdev_tls", None)),
        );
        assert_eq!(
            tls,
            "tetherly://pair?addrs=&port=45717&pin=12345678&name=Desk&relay=relay%2Btls%3A%2F%2Frelay.example.com%3A45722&device_id=tdev_tls"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dial_peer_handler_uses_one_shot_pin_without_mutating_inbound_pin() {
        let (a, dir_a) =
            crate::runtime::clipboard_policy_tests::temp_test_node("ui-dial-one-shot-a");
        let (b, dir_b) =
            crate::runtime::clipboard_policy_tests::temp_test_node("ui-dial-one-shot-b");
        b.spawn_listeners().await.unwrap();

        let inbound_pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        let outbound_pin = tetherly_core::pin::parse_pin("49307152").unwrap();
        a.set_pin(inbound_pin);
        let inbound_before = a.pin_report();
        b.set_pin(outbound_pin);

        let body = serde_json::json!({
            "addr": b.control_addr().to_string(),
            "pin": tetherly_core::pin::format_pin(&outbound_pin),
        });
        let resp = super::dial_peer(&a, body.to_string().as_bytes())
            .await
            .expect("dial_peer handler succeeds");
        assert_eq!(resp.code, 200);
        let rep: DialReport = serde_json::from_slice(&resp.body).unwrap();
        assert!(rep.ok);
        assert_eq!(rep.addr, b.control_addr().to_string());

        assert_eq!(
            a.pin_report(),
            inbound_before,
            "POST /pairing/dial must not overwrite or consume armed inbound PIN"
        );

        // Invalid dial or bad PIN must also leave armed inbound PIN untouched.
        let bad_body = serde_json::json!({
            "addr": "127.0.0.1:1",
            "pin": "not-a-pin",
        });
        let err_resp = super::dial_peer(&a, bad_body.to_string().as_bytes())
            .await
            .expect_err("bad pin returns 400");
        assert_eq!(err_resp.code, 400);
        assert_eq!(a.pin_report(), inbound_before);

        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }
}
