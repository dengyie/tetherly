// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Loopback API proxy: the shell's `invoke("api", {method, path, body})`
//! lands here, and this module speaks HTTP/1.1 to the daemon on 127.0.0.1.
//!
//! Hand-rolled like the daemon's own `uihttp` — the workspace carries no
//! HTTP client crate, and the surface is tiny: the daemon answers JSON
//! responses with `Content-Length` + `Connection: close`, so a request is
//! write-head + write-body + read-to-EOF. The token is attached here and
//! never crosses into the WebView's JS context (§4.4).

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// What the WebView gets back: status + parsed JSON body (or null for 204).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProxyReply {
    pub status: u16,
    /// JSON value or null; non-2xx carries the daemon's `{"error": …}` body.
    pub body: serde_json::Value,
}

/// Raw binary response returned for high-frequency endpoints (`/api/v1/screen/frame`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyBytesReply {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum ProxyError {
    /// Daemon unreachable / connection died mid-request.
    Io(std::io::Error),
    /// Response violated the framing the daemon guarantees.
    BadResponse(&'static str),
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProxyError::Io(e) => write!(f, "daemon unreachable: {e}"),
            ProxyError::BadResponse(m) => write!(f, "bad daemon response: {m}"),
        }
    }
}

/// One proxied request with `tetherly_loopback::{CONNECT_TIMEOUT, REQUEST_TIMEOUT}`.
/// `path` starts with `/api/v1`; body is the already serialized JSON (or absent).
pub async fn request(
    port: u16,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<ProxyReply, ProxyError> {
    request_with_timeouts(
        port,
        token,
        method,
        path,
        body,
        tetherly_loopback::CONNECT_TIMEOUT,
        tetherly_loopback::REQUEST_TIMEOUT,
    )
    .await
}

pub(crate) async fn request_with_timeouts(
    port: u16,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    connect_timeout: std::time::Duration,
    request_timeout: std::time::Duration,
) -> Result<ProxyReply, ProxyError> {
    let body_bytes = body
        .map(serde_json::to_vec)
        .transpose()
        .map_err(|_| ProxyError::BadResponse("body not serializable"))?;
    let (status, body_raw) = raw_request_with_timeouts(
        port,
        token,
        method,
        path,
        body_bytes.as_deref(),
        connect_timeout,
        request_timeout,
    )
    .await?;
    let body = if body_raw.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&body_raw).map_err(|_| ProxyError::BadResponse("body not json"))?
    };
    Ok(ProxyReply { status, body })
}

/// Binary GET request without JSON deserialization overhead.
pub async fn request_bytes_with_timeouts(
    port: u16,
    token: &str,
    path: &str,
    connect_timeout: std::time::Duration,
    request_timeout: std::time::Duration,
) -> Result<ProxyBytesReply, ProxyError> {
    let (status, body) = raw_request_with_timeouts(
        port,
        token,
        "GET",
        path,
        None,
        connect_timeout,
        request_timeout,
    )
    .await?;
    Ok(ProxyBytesReply { status, body })
}

async fn raw_request_with_timeouts(
    port: u16,
    token: &str,
    method: &str,
    path: &str,
    body_bytes: Option<&[u8]>,
    connect_timeout: std::time::Duration,
    request_timeout: std::time::Duration,
) -> Result<(u16, Vec<u8>), ProxyError> {
    // Defense in depth: the WebView may only reach the versioned API on the
    // loopback UI port, never arbitrary paths (§5.1 capabilities minimalism).
    if !path.starts_with("/api/v1/") && path != "/api/v1" {
        return Err(ProxyError::BadResponse("path outside /api/v1 rejected"));
    }
    let method = method.to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(ProxyError::BadResponse("method not allowed"));
    }

    let mut stream = tokio::time::timeout(connect_timeout, TcpStream::connect(("127.0.0.1", port)))
        .await
        .map_err(|_| {
            ProxyError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "loopback proxy connect timed out",
            ))
        })?
        .map_err(ProxyError::Io)?;

    let mut head = format!(
        "{method} {path} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Authorization: Bearer {token}\r\n\
         Tetherly-Client: tauri/1.0.0\r\n\
         Connection: close\r\n"
    );
    if let Some(b) = body_bytes {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    head.push_str("\r\n");

    let raw = tokio::time::timeout(request_timeout, async {
        stream.write_all(head.as_bytes()).await?;
        if let Some(b) = body_bytes {
            stream.write_all(b).await?;
        }
        stream.flush().await?;

        read_http_response(&mut stream).await
    })
    .await
    .map_err(|_| {
        ProxyError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "loopback proxy request timed out",
        ))
    })?
    .map_err(ProxyError::Io)?;

    parse_raw_reply_owned(raw)
}

/// Read an HTTP response until `Content-Length` bytes arrive, 204 headers
/// complete, or EOF closes the stream, so a server omitting `Connection: close`
/// does not stall until timeout.
async fn read_http_response(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::with_capacity(16 * 1024);
    let mut buf = [0u8; 8192];
    let mut expected_total: Option<usize> = None;
    loop {
        if let Some(total) = expected_total {
            if raw.len() >= total {
                break;
            }
        }
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if expected_total.is_none() {
            if let Some(sep) = find_header_end(&raw) {
                let head = String::from_utf8_lossy(&raw[..sep]);
                let mut lines = head.split("\r\n");
                let status_line = lines.next().unwrap_or("");
                let is_204 = status_line.split_whitespace().nth(1) == Some("204");
                let cl = lines.find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                });
                if let Some(len) = cl {
                    expected_total = Some(sep + 4 + len);
                    let extra = (sep + 4 + len)
                        .saturating_sub(raw.len())
                        .min(32 * 1024 * 1024);
                    if extra > 0 {
                        raw.reserve(extra);
                    }
                } else if is_204 {
                    expected_total = Some(sep + 4);
                }
            }
        }
    }
    Ok(raw)
}

fn parse_raw_reply_owned(mut raw: Vec<u8>) -> Result<(u16, Vec<u8>), ProxyError> {
    let sep = find_header_end(&raw).ok_or(ProxyError::BadResponse("no header terminator"))?;
    let (status, content_length) = {
        let head = std::str::from_utf8(&raw[..sep])
            .map_err(|_| ProxyError::BadResponse("head not utf8"))?;
        let mut lines = head.split("\r\n");
        let status_line = lines
            .next()
            .ok_or(ProxyError::BadResponse("empty response"))?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or(ProxyError::BadResponse("no status code"))?;

        let mut content_length: Option<usize> = None;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_length = v.trim().parse().ok();
                }
            }
        }
        (status, content_length)
    };
    let body_start = sep + 4;
    if let Some(n) = content_length {
        let need = body_start
            .checked_add(n)
            .ok_or(ProxyError::BadResponse("truncated body"))?;
        if raw.len() < need {
            return Err(ProxyError::BadResponse("truncated body"));
        }
        raw.truncate(need);
    }
    raw.drain(..body_start);
    Ok((status, raw))
}

#[cfg(test)]
fn parse_raw_reply(raw: &[u8]) -> Result<(u16, Vec<u8>), ProxyError> {
    parse_raw_reply_owned(raw.to_vec())
}

/// Split head/body, find Content-Length and the status code, and parse the
/// JSON body. The daemon never chunks JSON responses (uihttp
/// `write_http_response`), so read-to-EOF + Content-Length slice is exact.
#[cfg(test)]
fn parse_reply(raw: &[u8]) -> Result<ProxyReply, ProxyError> {
    let (status, body_raw) = parse_raw_reply(raw)?;
    let body = if body_raw.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&body_raw).map_err(|_| ProxyError::BadResponse("body not json"))?
    };
    Ok(ProxyReply { status, body })
}

/// Index of the `\r\n\r\n` boundary.
fn find_header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reply_reads_status_and_json_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
        let r = parse_reply(raw).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body["ok"], true);
    }

    #[test]
    fn parse_reply_error_body_and_204() {
        let raw = b"HTTP/1.1 404 Not Found\r\nContent-Length: 44\r\n\r\n{\"error\":{\"code\":\"not_found\",\"message\":\"x\"}}";
        let r = parse_reply(raw).unwrap();
        assert_eq!(r.status, 404);
        assert_eq!(r.body["error"]["code"], "not_found");

        let r = parse_reply(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
        assert_eq!(r.status, 204);
        assert_eq!(r.body, serde_json::Value::Null);
    }

    #[test]
    fn request_rejects_paths_outside_v1_and_bad_methods() {
        // These run the early-return guards: no daemon needed.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let err = request(1, "t", "GET", "/api/file/inbox", None).await;
            assert!(matches!(err, Err(ProxyError::BadResponse(_))), "{err:?}");
            let err = request(1, "t", "TRACE", "/api/v1/health", None).await;
            assert!(matches!(err, Err(ProxyError::BadResponse(_))), "{err:?}");
        });
    }

    /// Full round trip against an in-process mock daemon: assert the exact
    /// request line/headers the shell sends, answer with JSON, see the reply.
    #[tokio::test]
    async fn round_trip_against_mock_daemon() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            // Read until the full request is here: head + body can arrive in
            // separate TCP segments, so a single read is a race.
            let mut raw: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = s.read(&mut buf).await.unwrap();
                raw.extend_from_slice(&buf[..n]);
                let Some(h) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let len = String::from_utf8_lossy(&raw[..h])
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                if raw.len() >= h + 4 + len {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&raw).to_string();
            assert!(
                req.starts_with("PATCH /api/v1/settings HTTP/1.1\r\n"),
                "{req}"
            );
            assert!(req.contains("Authorization: Bearer sekret\r\n"), "{req}");
            assert!(req.contains("Host: 127.0.0.1:"), "{req}");
            assert!(req.contains("Content-Type: application/json\r\n"), "{req}");
            assert!(req.contains("\"name\":\"Desk\""), "{req}");
            let body = br#"{"general":{"name":"Desk"}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            s.write_all(resp.as_bytes()).await.unwrap();
            s.write_all(body).await.unwrap();
        });
        let reply = request(
            port,
            "sekret",
            "PATCH",
            "/api/v1/settings",
            Some(&serde_json::json!({"name": "Desk"})),
        )
        .await
        .unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body["general"]["name"], "Desk");
    }

    #[tokio::test]
    async fn unreachable_daemon_maps_to_io_error() {
        // Port 1 on loopback: nothing listens there.
        let err = request(1, "t", "GET", "/api/v1/health", None).await;
        assert!(matches!(err, Err(ProxyError::Io(_))), "{err:?}");
    }

    #[tokio::test]
    async fn stalled_daemon_enforces_request_timeout() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = tokio::spawn(async move {
            let (_s, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        });
        let err = request_with_timeouts(
            port,
            "t",
            "GET",
            "/api/v1/health",
            None,
            std::time::Duration::from_millis(500),
            std::time::Duration::from_millis(80),
        )
        .await;
        match err {
            Err(ProxyError::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::TimedOut),
            other => panic!("expected TimedOut error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn binary_frame_request_handles_200_and_204() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            // 1st request -> 200 binary RGBA packet
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await.unwrap();
            let payload: Vec<u8> = vec![
                1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 10, 20, 30, 255,
            ];
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            s.write_all(resp.as_bytes()).await.unwrap();
            s.write_all(&payload).await.unwrap();

            // 2nd request -> 204 No Content
            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut buf).await.unwrap();
            s2.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });

        let ok_reply = request_bytes_with_timeouts(
            port,
            "tok",
            "/api/v1/screen/frame?after_seq=0",
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(ok_reply.status, 200);
        assert_eq!(ok_reply.body.len(), 20);
        assert_eq!(&ok_reply.body[16..20], &[10, 20, 30, 255]);

        let empty_reply = request_bytes_with_timeouts(
            port,
            "tok",
            "/api/v1/screen/frame?after_seq=1",
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(empty_reply.status, 204);
        assert!(empty_reply.body.is_empty());
    }

    #[test]
    fn parse_reply_rejects_truncated_content_length_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\n\r\nshort";
        let err = parse_raw_reply(raw).unwrap_err();
        assert!(matches!(err, ProxyError::BadResponse("truncated body")));
    }
}
