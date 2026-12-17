// SPDX-License-Identifier: Apache-2.0 OR MIT
//! QR pairing URI parser (`tetherly://pair?addrs=...&port=...&pin=...&name=...`).

use tetherly_core::pin::parse_pin;
use tetherly_net::relay::RelayEndpoint;

const DEFAULT_CONTROL_PORT: u16 = 45717;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairUri {
    pub addrs: Vec<String>,
    pub port: u16,
    pub pin: Option<String>,
    pub name: Option<String>,
    pub relay_addr: Option<String>,
    pub device_id: Option<String>,
    pub relay_token: Option<String>,
}

impl PairUri {
    /// Convert a parsed pairing URI into the Frozen Contract #1 JSON object.
    pub fn to_json_value(&self) -> serde_json::Value {
        let relay_is_tls = self
            .relay_addr
            .as_deref()
            .and_then(|raw| RelayEndpoint::parse(raw).ok())
            .is_some_and(|ep| matches!(ep, RelayEndpoint::Tls { .. }));
        let has_relay_token = self
            .relay_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty());
        serde_json::json!({
            "ok": true,
            "addrs": self.addrs,
            "port": self.port,
            "pin": self.pin.as_deref().unwrap_or(""),
            "name": self.name.as_deref().unwrap_or(""),
            "relay_server": self.relay_addr.as_deref().unwrap_or(""),
            "relay_token": self.relay_token.as_deref().unwrap_or(""),
            "has_relay_token": has_relay_token,
            "relay_is_tls": relay_is_tls,
            "device_id": self.device_id.as_deref().unwrap_or(""),
            "error": ""
        })
    }

    /// Build the Frozen Contract #1 error JSON object.
    pub fn error_json(err: &str) -> serde_json::Value {
        serde_json::json!({
            "ok": false,
            "addrs": [],
            "port": DEFAULT_CONTROL_PORT,
            "pin": "",
            "name": "",
            "relay_server": "",
            "relay_token": "",
            "has_relay_token": false,
            "relay_is_tls": false,
            "device_id": "",
            "error": err
        })
    }
}

/// Validate a relay server endpoint using [`RelayEndpoint::parse`], returning
/// the trimmed endpoint string.
pub(crate) fn validate_relay_addr(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("relay address contains invalid whitespace or control characters".to_string());
    }
    RelayEndpoint::parse(trimmed)
        .map_err(|e| format!("invalid relay endpoint '{trimmed}': {e}"))?;
    Ok(trimmed.to_string())
}

/// Validate a relay bearer token (non-empty printable ASCII graphic bytes, max 128, not `"-"`).
pub(crate) fn validate_relay_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("relay_token must not be empty".to_string());
    }
    if trimmed == "-" {
        return Err("relay_token cannot be '-'".to_string());
    }
    if trimmed.len() > 128 {
        return Err("relay_token exceeds 128 bytes".to_string());
    }
    if !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("relay_token must contain only printable ASCII graphic bytes".to_string());
    }
    Ok(trimmed.to_string())
}

fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err("truncated percent-escape in URI".to_string());
                }
                let hi = decode_hex_nibble(bytes[i + 1])
                    .ok_or_else(|| "invalid hex digit in percent-escape".to_string())?;
                let lo = decode_hex_nibble(bytes[i + 2])
                    .ok_or_else(|| "invalid hex digit in percent-escape".to_string())?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "invalid UTF-8 in percent-encoded URI".to_string())
}

/// Parse `tetherly://pair?addrs=192.168.1.50,10.144.144.10&port=45717&pin=84920193&name=home-win`.
pub fn parse_pair_uri(raw: &str) -> Result<PairUri, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty pairing URI".to_string());
    }

    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let rest = without_frag
        .strip_prefix("tetherly://")
        .ok_or_else(|| "pairing URI must start with tetherly://pair".to_string())?;

    let (authority, query) = match rest.split_once('?') {
        Some((a, q)) => (a, q),
        None => (rest, ""),
    };

    let authority = authority.trim_end_matches('/');
    if !authority.eq_ignore_ascii_case("pair") {
        return Err("pairing URI host must be 'pair'".to_string());
    }
    if query.is_empty() {
        return Err("pairing URI missing query parameters".to_string());
    }

    let mut addrs: Vec<String> = Vec::new();
    let mut port: u16 = DEFAULT_CONTROL_PORT;
    let mut pin: Option<String> = None;
    let mut name: Option<String> = None;
    let mut relay_addr: Option<String> = None;
    let mut device_id: Option<String> = None;
    let mut relay_token: Option<String> = None;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k)?.trim().to_ascii_lowercase();
        let val = percent_decode(v)?;
        match key.as_str() {
            "addrs" | "addr" => {
                for entry in val.split(',') {
                    let candidate = entry.trim();
                    if candidate.is_empty() {
                        continue;
                    }
                    if candidate
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control())
                    {
                        return Err(
                            "address contains invalid whitespace or control characters".to_string()
                        );
                    }
                    if !addrs.iter().any(|existing| existing == candidate) {
                        addrs.push(candidate.to_string());
                    }
                }
            }
            "port" => {
                let p_str = val.trim();
                if !p_str.is_empty() {
                    let parsed = p_str
                        .parse::<u16>()
                        .map_err(|_| format!("invalid port '{p_str}'"))?;
                    if parsed == 0 {
                        return Err("port must be in 1..=65535".to_string());
                    }
                    port = parsed;
                }
            }
            "pin" => {
                let p_str = val.trim();
                if !p_str.is_empty() {
                    let digits =
                        parse_pin(p_str).map_err(|_| "PIN must be 8 digits".to_string())?;
                    let compact: String = digits.iter().map(|d| (b'0' + *d) as char).collect();
                    pin = Some(compact);
                }
            }
            "name" => {
                let n = val.trim();
                if !n.is_empty() {
                    name = Some(n.to_string());
                }
            }
            "relay" | "relay_server" | "relay_addr" => {
                let r = val.trim();
                if !r.is_empty() {
                    relay_addr = Some(validate_relay_addr(r)?);
                }
            }
            "device_id" => {
                let d = val.trim();
                if !d.is_empty() {
                    device_id = Some(d.to_string());
                }
            }
            "relay_token" => {
                let t = val.trim();
                if !t.is_empty() {
                    relay_token = Some(validate_relay_token(t)?);
                }
            }
            _ => {}
        }
    }

    if addrs.is_empty() && relay_addr.is_none() {
        return Err(
            "pairing URI must include at least one address in 'addrs' or 'relay'".to_string(),
        );
    }

    Ok(PairUri {
        addrs,
        port,
        pin,
        name,
        relay_addr,
        device_id,
        relay_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_pair_uri() {
        let parsed = parse_pair_uri(
            "tetherly://pair?addrs=192.168.1.50,10.144.144.10&port=45717&pin=84920193&name=home-win",
        )
        .unwrap();
        assert_eq!(
            parsed,
            PairUri {
                addrs: vec!["192.168.1.50".into(), "10.144.144.10".into()],
                port: 45717,
                pin: Some("84920193".into()),
                name: Some("home-win".into()),
                relay_addr: None,
                device_id: None,
                relay_token: None,
            }
        );
    }

    #[test]
    fn parses_relay_pair_uri_with_and_without_addrs() {
        let parsed = parse_pair_uri(
            "tetherly://pair?addrs=&port=45717&pin=12345678&name=Desk&relay=relay.example.com%3A45721&device_id=tdev_abc&relay_token=tok%2B1%2F2",
        )
        .unwrap();
        assert!(parsed.addrs.is_empty());
        assert_eq!(parsed.port, 45717);
        assert_eq!(parsed.pin.as_deref(), Some("12345678"));
        assert_eq!(parsed.name.as_deref(), Some("Desk"));
        assert_eq!(
            parsed.relay_addr.as_deref(),
            Some("relay.example.com:45721")
        );
        assert_eq!(parsed.device_id.as_deref(), Some("tdev_abc"));
        assert_eq!(parsed.relay_token.as_deref(), Some("tok+1/2"));

        let json = parsed.to_json_value();
        assert_eq!(json["relay_server"], "relay.example.com:45721");
        assert_eq!(json["relay_token"], "tok+1/2");
        assert_eq!(json["has_relay_token"], true);
        assert_eq!(json["relay_is_tls"], false);
        assert_eq!(json["device_id"], "tdev_abc");
    }

    #[test]
    fn preserves_explicit_tls_relay_endpoint() {
        let parsed = parse_pair_uri(
            "tetherly://pair?addrs=&port=45717&pin=12345678&relay=relay%2Btls%3A%2F%2Frelay.example.com%3A45722&device_id=tdev_tls",
        )
        .unwrap();
        assert_eq!(
            parsed.relay_addr.as_deref(),
            Some("relay+tls://relay.example.com:45722")
        );
        assert_eq!(parsed.device_id.as_deref(), Some("tdev_tls"));
        let json = parsed.to_json_value();
        assert_eq!(json["has_relay_token"], false);
        assert_eq!(json["relay_is_tls"], true);
    }

    #[test]
    fn rejects_invalid_relay_endpoint_or_token() {
        assert!(
            parse_pair_uri("tetherly://pair?relay=https%3A%2F%2Frelay.example.com%3A45722")
                .is_err()
        );
        assert!(parse_pair_uri("tetherly://pair?relay=relay.example.com%3A45721%2Fpath").is_err());
        assert!(parse_pair_uri("tetherly://pair?relay=::1:45721").is_err());
        assert!(parse_pair_uri("tetherly://pair?relay=relay.example.com%3A0").is_err());
        assert!(parse_pair_uri("tetherly://pair?addrs=1.2.3.4&relay_token=-").is_err());
        assert!(parse_pair_uri("tetherly://pair?addrs=1.2.3.4&relay_token=bad%20token").is_err());
        let long_tok = "a".repeat(129);
        assert!(parse_pair_uri(&format!(
            "tetherly://pair?addrs=1.2.3.4&relay_token={long_tok}"
        ))
        .is_err());
        let err = PairUri::error_json("bad");
        assert_eq!(err["has_relay_token"], false);
        assert_eq!(err["relay_is_tls"], false);
    }

    #[test]
    fn defaults_port_and_decodes_percent_encoded_name() {
        let parsed = parse_pair_uri(
            "tetherly://pair?addrs=10.0.0.5&name=Mango%27s%20%E7%94%B5%E8%84%91&pin=1234%205678",
        )
        .unwrap();
        assert_eq!(parsed.port, 45717);
        assert_eq!(parsed.addrs, vec!["10.0.0.5"]);
        assert_eq!(parsed.name.as_deref(), Some("Mango's 电脑"));
        assert_eq!(parsed.pin.as_deref(), Some("12345678"));
    }

    #[test]
    fn rejects_invalid_uris() {
        assert!(parse_pair_uri("").is_err());
        assert!(parse_pair_uri("https://pair?addrs=1.2.3.4").is_err());
        assert!(parse_pair_uri("tetherly://other?addrs=1.2.3.4").is_err());
        assert!(parse_pair_uri("tetherly://pair?port=45717").is_err());
        assert!(parse_pair_uri("tetherly://pair?addrs=1.2.3.4&port=0").is_err());
        assert!(parse_pair_uri("tetherly://pair?addrs=1.2.3.4&port=70000").is_err());
        assert!(parse_pair_uri("tetherly://pair?addrs=1.2.3.4&pin=1234").is_err());
    }
}
