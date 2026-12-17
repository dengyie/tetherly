// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Blind relay status and configuration CLI commands.

use super::*;

fn relay_unreachable_err(ui_port: u16, err: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!(
        "no running node reachable on 127.0.0.1:{ui_port} ({err}); \
         start one with `tetherly --data-dir <dir> run` first"
    )
}

pub(crate) fn build_relay_config_patch(
    enabled: Option<bool>,
    addr: Option<String>,
    token: Option<String>,
) -> Result<tetherly_api::RelayConfigPatch> {
    let patch = tetherly_api::RelayConfigPatch {
        enabled,
        addr,
        token,
    };
    if patch.is_empty() {
        anyhow::bail!("specify at least one of --enabled, --addr, or --token");
    }
    Ok(patch)
}

pub(crate) fn format_relay_status(st: &tetherly_api::RelayStatus) -> String {
    let enabled = if st.enabled { "enabled" } else { "disabled" };
    let connected = if st.connected {
        "connected"
    } else {
        "disconnected"
    };
    let addr = st
        .addr
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("(none)");
    let token = if st.has_token { "configured" } else { "none" };
    let mut out = format!("Relay: {enabled}, {connected}, addr: {addr}, token: {token}");
    if let Some(ref err) = st.last_error {
        out.push_str(&format!("\nLast error: {err}"));
    }
    out
}

/// `tetherly relay` -- Query or update blind relay registration settings.
pub async fn relay(action: RelayCmd) -> Result<()> {
    match action {
        RelayCmd::Status { json, ui_port } => {
            let (code, resp) = crate::loopback_get(ui_port, "/api/v1/relay")
                .await
                .map_err(|e| relay_unreachable_err(ui_port, e))?;
            if code != 200 {
                anyhow::bail!(
                    "node refused relay status query (HTTP {code}): {}",
                    String::from_utf8_lossy(&resp)
                );
            }
            if json {
                println!("{}", String::from_utf8_lossy(&resp));
            } else {
                let st: tetherly_api::RelayStatus = serde_json::from_slice(&resp)
                    .map_err(|e| anyhow::anyhow!("bad response: {e}"))?;
                println!("{}", format_relay_status(&st));
            }
        }
        RelayCmd::Config {
            enabled,
            addr,
            token,
            json,
            ui_port,
        } => {
            let patch = build_relay_config_patch(enabled, addr, token)?;
            let body = serde_json::to_vec(&patch)?;
            let (code, resp) = crate::loopback_request(
                ui_port,
                "PATCH",
                "/api/v1/relay",
                Some(&body),
                crate::api_token_for(ui_port).as_deref(),
            )
            .await
            .map_err(|e| relay_unreachable_err(ui_port, e))?;
            if code != 200 {
                anyhow::bail!(
                    "node refused relay config update (HTTP {code}): {}",
                    String::from_utf8_lossy(&resp)
                );
            }
            if json {
                println!("{}", String::from_utf8_lossy(&resp));
            } else {
                let st: tetherly_api::RelayStatus = serde_json::from_slice(&resp)
                    .map_err(|e| anyhow::anyhow!("bad response: {e}"))?;
                println!("{}", format_relay_status(&st));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_patch_requires_at_least_one_field() {
        assert!(build_relay_config_patch(None, None, None).is_err());
        let p = build_relay_config_patch(
            Some(true),
            Some("relay+tls://relay.example.test:45722".into()),
            Some("secret".into()),
        )
        .unwrap();
        assert_eq!(p.enabled, Some(true));
        assert_eq!(
            p.addr.as_deref(),
            Some("relay+tls://relay.example.test:45722")
        );
        assert_eq!(p.token.as_deref(), Some("secret"));
    }

    #[test]
    fn format_relay_status_renders_fields_cleanly() {
        let st = tetherly_api::RelayStatus {
            enabled: true,
            connected: false,
            addr: Some("relay+tls://relay.example.test:45722".into()),
            has_token: true,
            last_error: Some("[tls_certificate] unknown issuer".into()),
        };
        let rendered = format_relay_status(&st);
        assert!(rendered.contains("enabled, disconnected"));
        assert!(rendered.contains("relay+tls://relay.example.test:45722"));
        assert!(rendered.contains("token: configured"));
        assert!(rendered.contains("[tls_certificate] unknown issuer"));
    }
}
