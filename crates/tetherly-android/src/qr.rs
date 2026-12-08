// SPDX-License-Identifier: Apache-2.0 OR MIT
//! QR pairing URI parser (`tetherly://pair?addrs=...&port=...&pin=...&name=...`).

use tetherly_core::pin::parse_pin;

const DEFAULT_CONTROL_PORT: u16 = 45717;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairUri {
    pub addrs: Vec<String>,
    pub port: u16,
    pub pin: Option<String>,
    pub name: Option<String>,
}

impl PairUri {
    /// Convert a parsed pairing URI into the Frozen Contract #1 JSON object.
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": true,
            "addrs": self.addrs,
            "port": self.port,
            "pin": self.pin.as_deref().unwrap_or(""),
            "name": self.name.as_deref().unwrap_or(""),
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
            "error": err
        })
    }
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
            _ => {}
        }
    }

    if addrs.is_empty() {
        return Err("pairing URI must include at least one address in 'addrs'".to_string());
    }

    Ok(PairUri {
        addrs,
        port,
        pin,
        name,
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
            }
        );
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
