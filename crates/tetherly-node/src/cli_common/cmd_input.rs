// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Input seat attach/release/status/policy/watch.

use super::*;

/// `tetherly input` -- Input arm of the top-level dispatch.
pub async fn input(action: InputCmd) -> Result<()> {
    match action {
        InputCmd::Start {
            peer,
            json,
            ui_port,
        } => {
            let payload = serde_json::json!({ "peer": peer });
            let bytes = serde_json::to_vec(&payload)?;
            let (code, resp) = crate::loopback_request(
                ui_port,
                "POST",
                "/api/v1/input/start",
                Some(&bytes),
                crate::api_token_for(ui_port).as_deref(),
            )
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "no running node reachable on 127.0.0.1:{ui_port} ({e}); \
                                 start one with `tetherly --data-dir <dir> run` first"
                )
            })?;
            if code != 200 {
                anyhow::bail!(
                    "input start failed (HTTP {code}): {}",
                    String::from_utf8_lossy(&resp)
                );
            }
            if json {
                println!("{}", String::from_utf8_lossy(&resp).trim());
            } else {
                let rep: tetherly_api::InputControl = serde_json::from_slice(&resp)
                    .map_err(|e| anyhow::anyhow!("bad response: {e}"))?;
                println!(
                    "Input channel connected. Cursor seat: {}, Peer: {}",
                    rep.seat,
                    rep.peer.as_deref().unwrap_or("none")
                );
            }
        }
        InputCmd::Stop { json, ui_port } => {
            let (code, resp) = crate::loopback_request(
                ui_port,
                "POST",
                "/api/v1/input/stop",
                Some(b"{}".as_slice()),
                crate::api_token_for(ui_port).as_deref(),
            )
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "no running node reachable on 127.0.0.1:{ui_port} ({e}); \
                                 start one with `tetherly --data-dir <dir> run` first"
                )
            })?;
            if code != 200 {
                anyhow::bail!(
                    "input stop failed (HTTP {code}): {}",
                    String::from_utf8_lossy(&resp)
                );
            }
            if json {
                println!("{}", String::from_utf8_lossy(&resp).trim());
            } else {
                let rep: tetherly_api::InputControl = serde_json::from_slice(&resp)
                    .map_err(|e| anyhow::anyhow!("bad response: {e}"))?;
                println!("Input channel disconnected. Cursor seat: {}", rep.seat);
            }
        }
        InputCmd::Status { json, ui_port } => {
            do_input_status(ui_port, json).await?;
        }
        InputCmd::Attach {
            peer,
            edge,
            x,
            y,
            json,
            ui_port,
        } => {
            do_input_attach(ui_port, &peer, edge, x, y, json).await?;
        }
        InputCmd::Release {
            reason,
            json,
            ui_port,
        } => {
            do_input_release(ui_port, reason, json).await?;
        }
        InputCmd::Policy {
            action,
            enable,
            allow_inbound,
            keyboard,
            mouse,
            hotkey,
            timeout,
            group,
            tag,
            device_type,
            clear_filters,
            keymap,
            edge,
            wheel_speed,
            json,
            ui_port,
        } => {
            do_input_policy(
                ui_port,
                action,
                enable,
                allow_inbound,
                keyboard,
                mouse,
                hotkey,
                timeout,
                group,
                tag,
                device_type,
                clear_filters,
                keymap,
                edge,
                wheel_speed,
                json,
            )
            .await?;
        }
        InputCmd::Watch { json, ui_port } => {
            do_input_watch(ui_port, json).await?;
        }
        InputCmd::Trace {
            limit,
            json,
            ui_port,
        } => {
            do_input_trace(ui_port, limit, json).await?;
        }
        InputCmd::Lock {
            on,
            off,
            toggle,
            mode,
            duration,
            json,
            ui_port,
        } => {
            do_input_lock(ui_port, on, off, toggle, mode, duration, json).await?;
        }
        InputCmd::Jump {
            peer,
            next,
            json,
            ui_port,
        } => {
            do_input_jump(ui_port, peer, next, json).await?;
        }
        InputCmd::Hotkeys {
            toggle_lock,
            emergency_reclaim,
            next_peer,
            sync_clip,
            reset,
            json,
            ui_port,
        } => {
            do_input_hotkeys(
                ui_port,
                toggle_lock,
                emergency_reclaim,
                next_peer,
                sync_clip,
                reset,
                json,
            )
            .await?;
        }
    }
    Ok(())
}

pub async fn do_input_lock(
    ui_port: u16,
    on: bool,
    off: bool,
    toggle: bool,
    mode: Option<String>,
    duration: Option<u64>,
    json: bool,
) -> Result<()> {
    let token = crate::api_token_for(ui_port);
    let (code, body) = if !on && !off && !toggle && mode.is_none() && duration.is_none() {
        crate::loopback_request(ui_port, "GET", "/api/v1/input/lock", None, token.as_deref())
            .await?
    } else {
        let mut req = serde_json::json!({});
        if toggle {
            req["toggle"] = serde_json::json!(true);
        } else if on {
            req["locked"] = serde_json::json!(true);
        } else if off {
            req["locked"] = serde_json::json!(false);
        }
        if let Some(m) = mode {
            req["mode"] = serde_json::json!(m);
        }
        if let Some(d) = duration {
            req["duration_secs"] = serde_json::json!(d);
        }
        let bytes = serde_json::to_vec(&req)?;
        crate::loopback_request(
            ui_port,
            "POST",
            "/api/v1/input/lock",
            Some(&bytes),
            token.as_deref(),
        )
        .await?
    };
    if code != 200 {
        anyhow::bail!(
            "input lock command failed (HTTP {code}): {}",
            String::from_utf8_lossy(&body)
        );
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body).trim());
    } else {
        let st: tetherly_api::InputLockStatus =
            serde_json::from_slice(&body).map_err(|e| anyhow::anyhow!("bad response: {e}"))?;
        println!(
            "Locked: {} (reason: {}, mode: {}, remaining_secs: {:?})",
            st.locked,
            st.lock_reason.as_deref().unwrap_or("none"),
            st.lock_mode,
            st.remaining_secs
        );
    }
    Ok(())
}

pub async fn do_input_jump(
    ui_port: u16,
    peer: Option<String>,
    next: bool,
    json: bool,
) -> Result<()> {
    let mut req = serde_json::json!({});
    if let Some(p) = peer {
        req["peer"] = serde_json::json!(p);
    }
    if next {
        req["next"] = serde_json::json!(true);
    }
    let bytes = serde_json::to_vec(&req)?;
    let (code, body) = crate::loopback_request(
        ui_port,
        "POST",
        "/api/v1/input/jump",
        Some(&bytes),
        crate::api_token_for(ui_port).as_deref(),
    )
    .await?;
    if code != 200 {
        anyhow::bail!(
            "input jump failed (HTTP {code}): {}",
            String::from_utf8_lossy(&body)
        );
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body).trim());
    } else {
        let rep: tetherly_api::InputJumpReport =
            serde_json::from_slice(&body).map_err(|e| anyhow::anyhow!("bad response: {e}"))?;
        println!(
            "{} -> seat={} peer={}",
            rep.message,
            rep.seat,
            rep.peer.as_deref().unwrap_or("local")
        );
    }
    Ok(())
}

pub async fn do_input_hotkeys(
    ui_port: u16,
    toggle_lock: Option<String>,
    emergency_reclaim: Option<String>,
    next_peer: Option<String>,
    sync_clip: Option<String>,
    reset: bool,
    json: bool,
) -> Result<()> {
    let token = crate::api_token_for(ui_port);
    let any_write = toggle_lock.is_some()
        || emergency_reclaim.is_some()
        || next_peer.is_some()
        || sync_clip.is_some()
        || reset;
    let (code, body) = if !any_write {
        crate::loopback_request(
            ui_port,
            "GET",
            "/api/v1/input/hotkeys",
            None,
            token.as_deref(),
        )
        .await?
    } else {
        let mut req = serde_json::json!({});
        if reset {
            req["reset_defaults"] = serde_json::json!(true);
        }
        if let Some(v) = toggle_lock {
            req["toggle_lock"] = serde_json::json!(v);
        }
        if let Some(v) = emergency_reclaim {
            req["emergency_reclaim"] = serde_json::json!(v);
        }
        if let Some(v) = next_peer {
            req["switch_next_peer"] = serde_json::json!(v);
        }
        if let Some(v) = sync_clip {
            req["sync_clipboard"] = serde_json::json!(v);
        }
        let bytes = serde_json::to_vec(&req)?;
        crate::loopback_request(
            ui_port,
            "PATCH",
            "/api/v1/input/hotkeys",
            Some(&bytes),
            token.as_deref(),
        )
        .await?
    };
    if code != 200 {
        anyhow::bail!(
            "input hotkeys failed (HTTP {code}): {}",
            String::from_utf8_lossy(&body)
        );
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body).trim());
    } else {
        let dto: tetherly_api::HotkeysConfigDto =
            serde_json::from_slice(&body).map_err(|e| anyhow::anyhow!("bad response: {e}"))?;
        println!(
            "Global Hotkeys (hooks_active={}):\n  toggle_lock:       {}\n  emergency_reclaim: {}\n  switch_next_peer:  {}\n  sync_clipboard:    {}\n  peer_jumps:        {}\n  conflicts:         {}",
            dto.hooks_active,
            dto.toggle_lock.as_deref().unwrap_or("(unset)"),
            dto.emergency_reclaim.as_deref().unwrap_or("(unset)"),
            dto.switch_next_peer.as_deref().unwrap_or("(unset)"),
            dto.sync_clipboard.as_deref().unwrap_or("(unset)"),
            dto.peer_jumps.len(),
            dto.conflicts.len()
        );
    }
    Ok(())
}

/// `tetherly input trace` -- dump the node's input-engine decision ring.
pub async fn do_input_trace(ui_port: u16, limit: usize, json: bool) -> Result<()> {
    let (code, body) = crate::loopback_request(
        ui_port,
        "GET",
        "/api/v1/input/trace",
        None,
        crate::api_token_for(ui_port).as_deref(),
    )
    .await
    .map_err(|e| {
        anyhow::anyhow!(
            "no running node reachable on 127.0.0.1:{ui_port} ({e}); \
                 start one with `tetherly --data-dir <dir> run` first"
        )
    })?;
    if code != 200 {
        anyhow::bail!(
            "failed to query input trace (HTTP {code}): {}",
            String::from_utf8_lossy(&body)
        );
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body).trim());
        return Ok(());
    }
    let rep: tetherly_api::InputTrace =
        serde_json::from_slice(&body).map_err(|e| anyhow::anyhow!("bad response: {e}"))?;
    print_input_trace(&rep, limit);
    Ok(())
}

pub fn print_input_trace(rep: &tetherly_api::InputTrace, limit: usize) {
    println!(
        "Input engine trace: seat={} channel_open={} entries={}/{}",
        rep.seat,
        rep.channel_open,
        rep.entries.len(),
        rep.capacity
    );
    let skip = if limit == 0 {
        0
    } else {
        rep.entries.len().saturating_sub(limit)
    };
    if skip > 0 {
        println!("  ... {skip} older entries omitted (--limit 0 shows all)");
    }
    let mut prev_ts: Option<u64> = None;
    for e in rep.entries.iter().skip(skip) {
        let gap = match prev_ts {
            Some(p) => format!("+{:>6}ms", e.ts_ms.saturating_sub(p)),
            None => "         ".to_string(),
        };
        println!("  {:>13} {gap}  {:<11} {}", e.ts_ms, e.kind, e.detail);
        prev_ts = Some(e.ts_ms);
    }
}

pub async fn do_input_attach(
    ui_port: u16,
    peer: &str,
    edge: Option<String>,
    x: Option<i32>,
    y: Option<i32>,
    json: bool,
) -> Result<()> {
    let mut req = serde_json::json!({
        "peer": peer,
    });
    if let Some(e) = edge {
        req["edge"] = serde_json::json!(e);
    }
    if let Some(xv) = x {
        req["x"] = serde_json::json!(xv);
    }
    if let Some(yv) = y {
        req["y"] = serde_json::json!(yv);
    }
    let (code, body) = crate::loopback_request(
        ui_port,
        "POST",
        "/api/v1/input/tunnel/attach",
        Some(&serde_json::to_vec(&req)?),
        crate::api_token_for(ui_port).as_deref(),
    )
    .await?;
    if code != 200 {
        let err_msg = String::from_utf8_lossy(&body);
        anyhow::bail!("failed to attach input tunnel (HTTP {code}): {err_msg}");
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body));
    } else {
        let v: serde_json::Value = serde_json::from_slice(&body)?;
        let sid = v["session_id"].as_str().unwrap_or("unknown");
        let peer_val = v["peer"].as_str().unwrap_or(peer);
        let accepted = v["accepted"]
            .as_bool()
            .or_else(|| v["ok"].as_bool())
            .unwrap_or(false);
        if accepted {
            println!("Virtual peripheral input tunnel attached successfully.");
            println!("  Session ID: {sid}");
            println!("  Peer:       {peer_val}");
            if let Some(w) = v["capture_width"].as_u64() {
                if let Some(h) = v["capture_height"].as_u64() {
                    println!("  Resolution: {w}x{h}");
                }
            }
        } else {
            let reason = v["reject_reason"].as_str().unwrap_or("rejected");
            println!("Input tunnel rejected by target: {reason}");
        }
    }
    Ok(())
}

pub async fn do_input_release(ui_port: u16, reason: Option<String>, json: bool) -> Result<()> {
    let mut req = serde_json::json!({});
    if let Some(r) = reason {
        req["reason"] = serde_json::json!(r);
    }
    let (code, body) = crate::loopback_request(
        ui_port,
        "POST",
        "/api/v1/input/tunnel/release",
        Some(&serde_json::to_vec(&req)?),
        crate::api_token_for(ui_port).as_deref(),
    )
    .await?;
    if code != 200 {
        let err_msg = String::from_utf8_lossy(&body);
        anyhow::bail!("failed to release input tunnel (HTTP {code}): {err_msg}");
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body));
    } else {
        let v: serde_json::Value = serde_json::from_slice(&body)?;
        let sid = v["session_id"].as_str().unwrap_or("none");
        let reason_val = v["reason"].as_str().unwrap_or("user requested");
        println!("Virtual peripheral input tunnel released ({reason_val}). Active session: {sid}");
    }
    Ok(())
}

pub async fn do_input_status(ui_port: u16, json: bool) -> Result<()> {
    let (code, body) = crate::loopback_request(
        ui_port,
        "GET",
        "/api/v1/input/tunnel",
        None,
        crate::api_token_for(ui_port).as_deref(),
    )
    .await?;
    if code != 200 {
        let err_msg = String::from_utf8_lossy(&body);
        anyhow::bail!("failed to query input tunnel status (HTTP {code}): {err_msg}");
    }
    if json {
        println!("{}", String::from_utf8_lossy(&body));
        return Ok(());
    }
    let v: serde_json::Value = serde_json::from_slice(&body)?;
    let active = v["active"].as_bool().unwrap_or(false);
    println!("Virtual Peripheral Input Tunnel Status:");
    println!("  Active Tunnel: {active}");
    if let Some(sess) = v.get("session").filter(|s| !s.is_null()) {
        let sid = sess["session_id"].as_str().unwrap_or("unknown");
        let peer = sess["peer_id"]
            .as_str()
            .or_else(|| sess["peer"].as_str())
            .unwrap_or("unknown");
        let role = sess["role"].as_str().unwrap_or("unknown");
        println!("  Session ID:    {sid}");
        println!("  Peer:          {peer}");
        println!("  Role:          {role}");
        if let Some(w) = sess["capture_width"].as_u64() {
            if let Some(h) = sess["capture_height"].as_u64() {
                println!("  Resolution:    {w}x{h}");
            }
        }
    }
    if let Some(pol) = v.get("policy").filter(|p| !p.is_null()) {
        let enabled = pol["enabled"].as_bool().unwrap_or(true);
        let inbound = pol["allow_inbound_control"].as_bool().unwrap_or(true);
        let kb = pol["allow_keyboard"].as_bool().unwrap_or(true);
        let mouse = pol["allow_mouse"].as_bool().unwrap_or(true);
        let hotkey = pol["hotkey_release_enabled"].as_bool().unwrap_or(true);
        let timeout = pol["idle_timeout_secs"].as_u64().unwrap_or(300);
        println!("Policy:");
        println!("  Enabled:       {enabled}");
        println!("  Inbound:       {inbound}");
        println!("  Forwarding:    keyboard={kb}, mouse={mouse}, hotkeys={hotkey}");
        println!("  Idle Timeout:  {timeout}s");
        let km = pol["keymap"].as_str().unwrap_or("none (identity)");
        println!("  Keymap:        {km}");
        let edge = pol["edge"].as_str().unwrap_or("right (default)");
        println!("  Edge:          {edge}");
        let ws = pol["wheel_speed"].as_f64().unwrap_or(1.0);
        println!("  Wheel Speed:   {ws}x");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn do_input_policy(
    ui_port: u16,
    action: Option<InputPolicySubCmd>,
    enable: Option<bool>,
    allow_inbound: Option<bool>,
    keyboard: Option<bool>,
    mouse: Option<bool>,
    hotkey: Option<bool>,
    timeout: Option<u64>,
    group: Option<Vec<String>>,
    tag: Option<Vec<String>>,
    device_type: Option<Vec<String>>,
    clear_filters: bool,
    keymap: Option<String>,
    edge: Option<String>,
    wheel_speed: Option<f64>,
    json: bool,
) -> Result<()> {
    let is_mutation = match &action {
        Some(InputPolicySubCmd::Set { .. }) => true,
        Some(InputPolicySubCmd::Show { .. }) => false,
        None => {
            enable.is_some()
                || allow_inbound.is_some()
                || keyboard.is_some()
                || mouse.is_some()
                || hotkey.is_some()
                || timeout.is_some()
                || group.is_some()
                || tag.is_some()
                || device_type.is_some()
                || clear_filters
                || keymap.is_some()
                || edge.is_some()
                || wheel_speed.is_some()
        }
    };

    if is_mutation {
        let mut req = serde_json::Map::new();
        match action {
            Some(InputPolicySubCmd::Set {
                enable: e,
                allow_inbound: ai,
                keyboard: kb,
                mouse: m,
                hotkey: hk,
                timeout: to,
                group: g,
                tag: t,
                device_type: dt,
                clear_filters: cf,
                keymap: km,
                edge: ed,
                wheel_speed: ws,
                ..
            }) => {
                if let Some(v) = e {
                    req.insert("enabled".into(), serde_json::json!(v));
                }
                if let Some(v) = ai {
                    req.insert("allow_inbound_control".into(), serde_json::json!(v));
                }
                if let Some(v) = kb {
                    req.insert("allow_keyboard".into(), serde_json::json!(v));
                }
                if let Some(v) = m {
                    req.insert("allow_mouse".into(), serde_json::json!(v));
                }
                if let Some(v) = hk {
                    req.insert("hotkey_release_enabled".into(), serde_json::json!(v));
                }
                if let Some(v) = to {
                    req.insert("idle_timeout_secs".into(), serde_json::json!(v));
                }
                if let Some(v) = g {
                    req.insert("allowed_groups".into(), serde_json::json!(v));
                }
                if let Some(v) = t {
                    req.insert("allowed_tags".into(), serde_json::json!(v));
                }
                if let Some(v) = dt {
                    req.insert("allowed_types".into(), serde_json::json!(v));
                }
                if cf {
                    req.insert("clear_filters".into(), serde_json::json!(true));
                }
                if let Some(v) = km {
                    req.insert("keymap".into(), serde_json::json!(v));
                }
                if let Some(v) = ed {
                    req.insert("edge".into(), serde_json::json!(v));
                }
                if let Some(v) = ws {
                    req.insert("wheel_speed".into(), serde_json::json!(v));
                }
            }
            _ => {
                if let Some(v) = enable {
                    req.insert("enabled".into(), serde_json::json!(v));
                }
                if let Some(v) = allow_inbound {
                    req.insert("allow_inbound_control".into(), serde_json::json!(v));
                }
                if let Some(v) = keyboard {
                    req.insert("allow_keyboard".into(), serde_json::json!(v));
                }
                if let Some(v) = mouse {
                    req.insert("allow_mouse".into(), serde_json::json!(v));
                }
                if let Some(v) = hotkey {
                    req.insert("hotkey_release_enabled".into(), serde_json::json!(v));
                }
                if let Some(v) = timeout {
                    req.insert("idle_timeout_secs".into(), serde_json::json!(v));
                }
                if let Some(v) = group {
                    req.insert("allowed_groups".into(), serde_json::json!(v));
                }
                if let Some(v) = tag {
                    req.insert("allowed_tags".into(), serde_json::json!(v));
                }
                if let Some(v) = device_type {
                    req.insert("allowed_types".into(), serde_json::json!(v));
                }
                if clear_filters {
                    req.insert("clear_filters".into(), serde_json::json!(true));
                }
                if let Some(v) = keymap {
                    req.insert("keymap".into(), serde_json::json!(v));
                }
                if let Some(v) = edge {
                    req.insert("edge".into(), serde_json::json!(v));
                }
                if let Some(v) = wheel_speed {
                    req.insert("wheel_speed".into(), serde_json::json!(v));
                }
            }
        }
        let body_bytes = serde_json::to_vec(&req)?;
        let (code, body) = crate::loopback_request(
            ui_port,
            "PATCH",
            "/api/v1/input/policy",
            Some(&body_bytes),
            crate::api_token_for(ui_port).as_deref(),
        )
        .await?;
        if code != 200 {
            let err_msg = String::from_utf8_lossy(&body);
            anyhow::bail!("failed to update input policy (HTTP {code}): {err_msg}");
        }
        if json {
            println!("{}", String::from_utf8_lossy(&body));
            return Ok(());
        }
        println!("Successfully updated virtual peripheral sharing policy.");
        print_input_policy_json(&body)?;
    } else {
        let (code, body) = crate::loopback_request(
            ui_port,
            "GET",
            "/api/v1/input/policy",
            None,
            crate::api_token_for(ui_port).as_deref(),
        )
        .await?;
        if code != 200 {
            let err_msg = String::from_utf8_lossy(&body);
            anyhow::bail!("failed to query input policy (HTTP {code}): {err_msg}");
        }
        if json {
            println!("{}", String::from_utf8_lossy(&body));
            return Ok(());
        }
        print_input_policy_json(&body)?;
    }
    Ok(())
}

pub fn print_input_policy_json(body: &[u8]) -> Result<()> {
    let val: serde_json::Value = serde_json::from_slice(body)?;
    let pol = if val.get("policy").is_some() {
        &val["policy"]
    } else {
        &val
    };

    let enabled = pol["enabled"].as_bool().unwrap_or(true);
    let allow_inbound = pol["allow_inbound_control"].as_bool().unwrap_or(true);
    let kb = pol["allow_keyboard"].as_bool().unwrap_or(true);
    let mouse = pol["allow_mouse"].as_bool().unwrap_or(true);
    let hotkey = pol["hotkey_release_enabled"].as_bool().unwrap_or(true);
    let timeout = pol["idle_timeout_secs"].as_u64().unwrap_or(300);
    let groups = pol["allowed_groups"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let tags = pol["allowed_tags"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let types = pol["allowed_types"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    println!("Virtual Peripheral & Input Tunnel Governance Policy:");
    println!("  Enabled:              {enabled}");
    println!("  Allow Inbound:        {allow_inbound}");
    println!("  Forward Keyboard:     {kb}");
    println!("  Forward Mouse:        {mouse}");
    println!("  Forward Hotkeys:      {hotkey}");
    println!("  Idle Timeout (s):     {timeout}");
    let km = pol["keymap"].as_str().unwrap_or("none (identity)");
    println!("  Keymap Profile:       {km}");
    let edge_str = pol["edge"].as_str().unwrap_or("right (default)");
    println!("  Edge Roaming:         {edge_str}");
    let ws = pol["wheel_speed"].as_f64().unwrap_or(1.0);
    println!("  Wheel Speed:          {ws}x");
    println!(
        "  Allowed Groups:       {}",
        if groups.is_empty() {
            "(all groups allowed)".to_string()
        } else {
            groups.join(", ")
        }
    );
    println!(
        "  Allowed Tags:         {}",
        if tags.is_empty() {
            "(all tags allowed)".to_string()
        } else {
            tags.join(", ")
        }
    );
    println!(
        "  Allowed Types:        {}",
        if types.is_empty() {
            "(all types allowed)".to_string()
        } else {
            types.join(", ")
        }
    );
    Ok(())
}

pub async fn do_input_watch(ui_port: u16, json: bool) -> Result<()> {
    let mut sse = crate::loopback_v1_events_connect(ui_port)
        .await
        .map_err(|e| {
            anyhow::anyhow!("failed to connect to loopback events stream (is node running?): {e}")
        })?;
    if !json {
        println!("Streaming live input tunnel events on 127.0.0.1:{ui_port}...");
    }
    while let Ok(Some(raw)) = sse.next_diagnostic().await {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            let kind = v["kind"].as_str().unwrap_or("");
            if kind == "input_tunnel_session_started"
                || kind == "input_tunnel_session_closed"
                || kind == "input_tunnel_policy_changed"
            {
                if json {
                    println!("{raw}");
                } else {
                    match kind {
                        "input_tunnel_session_started" => {
                            let sid = v["session_id"].as_str().unwrap_or("");
                            let peer = v["peer_alias"].as_str().unwrap_or("unknown");
                            let role = v["role"].as_str().unwrap_or("unknown");
                            println!("[input_tunnel_session_started] session={sid} peer={peer} role={role}");
                        }
                        "input_tunnel_session_closed" => {
                            let sid = v["session_id"].as_str().unwrap_or("");
                            let reason = v["reason"].as_str().unwrap_or("");
                            println!("[input_tunnel_session_closed] session={sid} reason={reason}");
                        }
                        "input_tunnel_policy_changed" => {
                            let en = v["enabled"].as_bool().unwrap_or(true);
                            let inbound = v["allow_inbound"].as_bool().unwrap_or(true);
                            println!("[input_tunnel_policy_changed] enabled={en} allow_inbound={inbound}");
                        }
                        _ => println!("[{kind}] {raw}"),
                    }
                }
            }
        }
    }
    Ok(())
}
