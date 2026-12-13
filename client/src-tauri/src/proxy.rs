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

/// One proxied request with the shared route-specific deadline policy.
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

const MAX_IDLE_CONNS_PER_PORT: usize = 4;
const IDLE_CONN_TTL: std::time::Duration = std::time::Duration::from_secs(8);
const MAX_RESP_HEADER_BYTES: usize = 64 * 1024;
const MAX_RESP_BYTES: usize = 64 * 1024 * 1024;

struct PooledConn {
    port: u16,
    stream: TcpStream,
    returned_at: std::time::Instant,
}

static CONN_POOL: std::sync::OnceLock<std::sync::Mutex<Vec<PooledConn>>> =
    std::sync::OnceLock::new();

fn conn_pool() -> &'static std::sync::Mutex<Vec<PooledConn>> {
    CONN_POOL.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn take_pooled_conn(port: u16) -> Option<TcpStream> {
    let now = std::time::Instant::now();
    let mut guard = conn_pool().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|c| now.duration_since(c.returned_at) < IDLE_CONN_TTL);
    while let Some(idx) = guard.iter().rposition(|c| c.port == port) {
        let stream = guard.remove(idx).stream;
        match stream.try_read(&mut [0u8; 1]) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Some(stream),
            _ => continue,
        }
    }
    None
}

fn purge_pooled_conns(port: u16) {
    let mut guard = conn_pool().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|c| c.port != port);
}

fn return_pooled_conn(port: u16, stream: TcpStream) {
    let now = std::time::Instant::now();
    let mut guard = conn_pool().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|c| now.duration_since(c.returned_at) < IDLE_CONN_TTL);
    let count_for_port = guard.iter().filter(|c| c.port == port).count();
    if count_for_port >= MAX_IDLE_CONNS_PER_PORT {
        if let Some(oldest) = guard.iter().position(|c| c.port == port) {
            guard.remove(oldest);
        }
    }
    guard.push(PooledConn {
        port,
        stream,
        returned_at: now,
    });
}

async fn dial_conn(
    port: u16,
    connect_timeout: std::time::Duration,
) -> Result<TcpStream, ProxyError> {
    let stream = tokio::time::timeout(connect_timeout, TcpStream::connect(("127.0.0.1", port)))
        .await
        .map_err(|_| {
            ProxyError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "loopback proxy connect timed out",
            ))
        })?
        .map_err(ProxyError::Io)?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

fn is_stale_conn_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::UnexpectedEof
    )
}

fn finish_read_outcome(
    outcome: HttpReadOutcome,
    stream: TcpStream,
) -> Result<(Vec<u8>, TcpStream, bool), ProxyError> {
    if !outcome.headers_complete && outcome.raw.is_empty() {
        Err(ProxyError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "daemon closed connection before response headers",
        )))
    } else {
        Ok((outcome.raw, stream, outcome.can_reuse))
    }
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
    if path.is_empty() || path.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'#') {
        return Err(ProxyError::BadResponse("invalid path"));
    }
    if !path.starts_with("/api/v1/") && path != "/api/v1" {
        return Err(ProxyError::BadResponse("path outside /api/v1 rejected"));
    }
    if token.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
        return Err(ProxyError::BadResponse("invalid token"));
    }
    let method = method.to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(ProxyError::BadResponse("method not allowed"));
    }
    let is_get = method == "GET";

    let mut head = format!(
        "{method} {path} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Authorization: Bearer {token}\r\n\
         Tetherly-Client: tauri/1.0.0\r\n\
         Connection: keep-alive\r\n"
    );
    if let Some(b) = body_bytes {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    head.push_str("\r\n");

    let (raw, stream, can_reuse) = tokio::time::timeout(request_timeout, async {
        let mut from_pool = false;
        let mut stream = match take_pooled_conn(port) {
            Some(s) => {
                from_pool = true;
                s
            }
            None => dial_conn(port, connect_timeout).await?,
        };

        let first = send_and_read(&mut stream, head.as_bytes(), body_bytes).await;
        match first {
            Ok(outcome) if outcome.headers_complete => Ok((outcome.raw, stream, outcome.can_reuse)),
            Ok(outcome) => {
                if from_pool {
                    purge_pooled_conns(port);
                }
                // EOF before completing response headers: retry once only for idempotent GET on a pooled stream.
                if from_pool && is_get {
                    let mut fresh = dial_conn(port, connect_timeout).await?;
                    match send_and_read(&mut fresh, head.as_bytes(), body_bytes).await {
                        Ok(o) => finish_read_outcome(o, fresh),
                        Err((e, _)) => Err(ProxyError::Io(e)),
                    }
                } else {
                    finish_read_outcome(outcome, stream)
                }
            }
            Err((e, headers_complete)) => {
                if from_pool {
                    purge_pooled_conns(port);
                }
                if from_pool && !headers_complete && is_get && is_stale_conn_error(&e) {
                    let mut fresh = dial_conn(port, connect_timeout).await?;
                    match send_and_read(&mut fresh, head.as_bytes(), body_bytes).await {
                        Ok(o) => finish_read_outcome(o, fresh),
                        Err((e, _)) => Err(ProxyError::Io(e)),
                    }
                } else {
                    Err(ProxyError::Io(e))
                }
            }
        }
    })
    .await
    .map_err(|_| {
        ProxyError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "loopback proxy request timed out",
        ))
    })??;

    let (status, body) = parse_raw_reply_owned(raw)?;
    if status == 401 {
        purge_pooled_conns(port);
    } else if can_reuse {
        return_pooled_conn(port, stream);
    }

    Ok((status, body))
}

struct HttpReadOutcome {
    raw: Vec<u8>,
    can_reuse: bool,
    headers_complete: bool,
}

async fn send_and_read(
    stream: &mut TcpStream,
    head: &[u8],
    body_bytes: Option<&[u8]>,
) -> Result<HttpReadOutcome, (std::io::Error, bool)> {
    stream.write_all(head).await.map_err(|e| (e, false))?;
    if let Some(b) = body_bytes {
        stream.write_all(b).await.map_err(|e| (e, false))?;
    }
    stream.flush().await.map_err(|e| (e, false))?;
    read_http_response(stream).await
}

fn has_connection_token(head: &str, token: &str) -> bool {
    head.split("\r\n").any(|line| {
        let Some((k, v)) = line.split_once(':') else {
            return false;
        };
        k.eq_ignore_ascii_case("connection")
            && v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token))
    })
}

/// Read an HTTP response until `Content-Length` bytes arrive, 204 headers
/// complete, or EOF closes the stream, so a server omitting `Connection: close`
/// does not stall until timeout.
async fn read_http_response(
    stream: &mut TcpStream,
) -> Result<HttpReadOutcome, (std::io::Error, bool)> {
    let mut raw = Vec::with_capacity(16 * 1024);
    let mut expected_total: Option<usize> = None;
    let mut headers_sep: Option<usize> = None;
    let mut server_keep_alive = false;
    let mut saw_eof = false;
    loop {
        if let Some(total) = expected_total {
            if raw.len() >= total {
                break;
            }
        }
        if raw.len() >= MAX_RESP_BYTES {
            return Err((
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "response exceeded 64 MiB limit",
                ),
                headers_sep.is_some(),
            ));
        }
        if raw.capacity() == raw.len() {
            let grow = match expected_total {
                Some(total) => total.saturating_sub(raw.len()).min(262_144),
                None => 16 * 1024,
            }
            .clamp(1, MAX_RESP_BYTES - raw.len());
            raw.reserve(grow);
        }
        let n = match stream.read_buf(&mut raw).await {
            Ok(n) => n,
            Err(e) => return Err((e, headers_sep.is_some())),
        };
        if n == 0 {
            saw_eof = true;
            break;
        }
        if headers_sep.is_none() {
            if let Some(sep) = find_header_end(&raw) {
                if sep > MAX_RESP_HEADER_BYTES {
                    return Err((
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "response headers exceeded 64 KiB limit",
                        ),
                        false,
                    ));
                }
                headers_sep = Some(sep);
                let head = String::from_utf8_lossy(&raw[..sep]);
                let mut lines = head.split("\r\n");
                let status_line = lines.next().unwrap_or("");
                let is_204 = status_line.split_whitespace().nth(1) == Some("204");
                server_keep_alive =
                    status_line.starts_with("HTTP/1.1") && !has_connection_token(&head, "close");
                let cl = lines.find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                });
                if let Some(len) = cl {
                    let Some(total) = sep.checked_add(4).and_then(|v| v.checked_add(len)) else {
                        return Err((
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "response content-length overflow",
                            ),
                            true,
                        ));
                    };
                    if total > MAX_RESP_BYTES {
                        return Err((
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "response exceeded 64 MiB limit",
                            ),
                            true,
                        ));
                    }
                    expected_total = Some(total);
                    let extra = total.saturating_sub(raw.len()).min(32 * 1024 * 1024);
                    if extra > 0 {
                        raw.reserve(extra);
                    }
                } else if is_204 {
                    expected_total = Some(sep + 4);
                }
            } else if raw.len() > MAX_RESP_HEADER_BYTES {
                return Err((
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "response headers exceeded 64 KiB limit",
                    ),
                    false,
                ));
            }
        }
    }
    let headers_complete = headers_sep.is_some();
    let can_reuse =
        !saw_eof && headers_complete && server_keep_alive && expected_total == Some(raw.len());
    Ok(HttpReadOutcome {
        raw,
        can_reuse,
        headers_complete,
    })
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
    let body = raw.split_off(body_start);
    Ok((status, body))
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

    #[test]
    fn parse_raw_reply_owned_extracts_large_body_cleanly() {
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nConnection: keep-alive\r\n\r\n";
        let mut raw = Vec::with_capacity(head.len() + 1_048_576);
        raw.extend_from_slice(head);
        let payload: Vec<u8> = (0..1_048_576).map(|i| (i % 251) as u8).collect();
        raw.extend_from_slice(&payload);
        let (status, body) = parse_raw_reply_owned(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body.len(), 1_048_576);
        assert_eq!(body, payload);
    }

    #[tokio::test]
    async fn keep_alive_pool_reuses_single_connection() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accept_count_srv = accept_count.clone();

        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            accept_count_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = vec![0u8; 4096];
            for idx in 1..=2 {
                let mut req = Vec::new();
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                    if req.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req_str = String::from_utf8_lossy(&req);
                assert!(
                    req_str
                        .to_ascii_lowercase()
                        .contains("connection: keep-alive"),
                    "{req_str}"
                );
                let body = format!("{{\"seq\":{idx}}}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                    body.len(),
                    body
                );
                s.write_all(resp.as_bytes()).await.unwrap();
                s.flush().await.unwrap();
            }
        });

        let r1 = request(port, "tok", "GET", "/api/v1/health", None)
            .await
            .unwrap();
        assert_eq!(r1.status, 200);
        assert_eq!(r1.body["seq"], 1);

        let r2 = request(port, "tok", "GET", "/api/v1/health", None)
            .await
            .unwrap();
        assert_eq!(r2.status, 200);
        assert_eq!(r2.body["seq"], 2);

        assert_eq!(accept_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stale_pooled_connection_retries_once_on_fresh_dial() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            // Connection 1: serve first request with keep-alive, then close socket.
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s1.read(&mut buf).await.unwrap();
            let body1 = br#"{"attempt":1}"#;
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                body1.len()
            );
            s1.write_all(resp1.as_bytes()).await.unwrap();
            s1.write_all(body1).await.unwrap();
            s1.flush().await.unwrap();
            drop(s1);

            // Connection 2: accept fresh dial retry after s1 closes.
            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut buf).await.unwrap();
            let body2 = br#"{"attempt":2}"#;
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body2.len()
            );
            s2.write_all(resp2.as_bytes()).await.unwrap();
            s2.write_all(body2).await.unwrap();
            s2.flush().await.unwrap();
        });

        let r1 = request(port, "tok", "GET", "/api/v1/health", None)
            .await
            .unwrap();
        assert_eq!(r1.body["attempt"], 1);
        // Yield briefly so server accepts/drops cleanly or closes s1 on retry.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let r2 = request(port, "tok", "GET", "/api/v1/health", None)
            .await
            .unwrap();
        assert_eq!(r2.status, 200);
        assert_eq!(r2.body["attempt"], 2);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_injected_path_or_token_bytes_and_enforces_idle_ttl() {
        assert_eq!(IDLE_CONN_TTL, std::time::Duration::from_secs(8));
        for bad_path in [
            "",
            "/api/v1/health HTTP/1.1",
            "/api/v1/health\r\nX: 1",
            "/api/v1/health#frag",
            "/api/v1/health\x7f",
        ] {
            let err = request(1, "tok", "GET", bad_path, None).await;
            assert!(
                matches!(err, Err(ProxyError::BadResponse(_))),
                "{bad_path:?}: {err:?}"
            );
        }
        for bad_tok in ["a\rb", "a\nb", "a\0b"] {
            let err = request(1, bad_tok, "GET", "/api/v1/health", None).await;
            assert!(
                matches!(err, Err(ProxyError::BadResponse("invalid token"))),
                "{bad_tok:?}: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn post_does_not_retry_on_stale_pooled_socket_and_401_purges_pool() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accept_count_srv = accept_count.clone();
        let server = tokio::spawn(async move {
            // 1. Keep-alive GET succeeds, then server drops socket immediately after responding.
            let (mut s1, _) = listener.accept().await.unwrap();
            accept_count_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = s1.read(&mut buf).await.unwrap();
            let b1 = br#"{"ok":true}"#;
            let r1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                b1.len()
            );
            s1.write_all(r1.as_bytes()).await.unwrap();
            s1.write_all(b1).await.unwrap();
            s1.flush().await.unwrap();
            // Wait until second request hits s1 before dropping? Actually close s1 after
            // reading the POST request so try_read doesn't discard before write, testing post-write no-retry!
            let _ = s1.read(&mut buf).await;
            drop(s1);

            // 2. If client wrongly retried POST, accept_count would reach 2. Wait briefly.
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        });

        let ok = request(port, "tok", "GET", "/api/v1/health", None)
            .await
            .unwrap();
        assert_eq!(ok.status, 200);

        let err = request(
            port,
            "tok",
            "POST",
            "/api/v1/settings",
            Some(&serde_json::json!({})),
        )
        .await;
        assert!(err.is_err(), "POST must not silently retry on stale socket");
        server.await.unwrap();
        assert_eq!(accept_count.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 401 purges pooled connections for that port.
        let listener2 = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let server2 = tokio::spawn(async move {
            let (mut s, _) = listener2.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await.unwrap();
            let b = br#"{"error":"unauthorized"}"#;
            let r = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                b.len()
            );
            s.write_all(r.as_bytes()).await.unwrap();
            s.write_all(b).await.unwrap();
        });
        let r401 = request(port2, "tok", "GET", "/api/v1/system", None)
            .await
            .unwrap();
        assert_eq!(r401.status, 401);
        server2.await.unwrap();
        assert!(take_pooled_conn(port2).is_none());
    }

    #[tokio::test]
    async fn oversized_response_headers_and_overflow_content_length_fail() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s1.read(&mut buf).await.unwrap();
            let huge =
                "X-Pad: ".to_string() + &"a".repeat(MAX_RESP_HEADER_BYTES + 128) + "\r\n\r\n";
            let _ = s1.write_all(b"HTTP/1.1 200 OK\r\n").await;
            let _ = s1.write_all(huge.as_bytes()).await;

            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut buf).await.unwrap();
            let _ = s2
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 67108865\r\nConnection: close\r\n\r\n",
                )
                .await;
        });

        let err1 = request(port, "tok", "GET", "/api/v1/health", None).await;
        assert!(matches!(err1, Err(ProxyError::Io(_))), "{err1:?}");

        let err2 = request(port, "tok", "GET", "/api/v1/health", None).await;
        assert!(matches!(err2, Err(ProxyError::Io(_))), "{err2:?}");
    }

    #[tokio::test]
    async fn non_get_empty_eof_before_headers_returns_unexpected_eof_without_retry() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accept_count_srv = accept_count.clone();

        let server = tokio::spawn(async move {
            // Warm up keep-alive pool with a 200 GET, then EOF cleanly after reading POST.
            let (mut s1, _) = listener.accept().await.unwrap();
            accept_count_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = s1.read(&mut buf).await.unwrap();
            let b1 = br#"{"ok":true}"#;
            let r1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                b1.len()
            );
            s1.write_all(r1.as_bytes()).await.unwrap();
            s1.write_all(b1).await.unwrap();
            s1.flush().await.unwrap();

            // Wait for POST head+body to arrive, then drop cleanly with 0 response bytes.
            let _ = s1.read(&mut buf).await;
            drop(s1);
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        });

        let ok = request(port, "tok", "GET", "/api/v1/health", None)
            .await
            .unwrap();
        assert_eq!(ok.status, 200);

        let err = request(
            port,
            "tok",
            "POST",
            "/api/v1/settings",
            Some(&serde_json::json!({})),
        )
        .await;
        match err {
            Err(ProxyError::Io(ref e)) => {
                assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof, "{e}");
            }
            other => panic!("expected ProxyError::Io(UnexpectedEof), got {other:?}"),
        }
        server.await.unwrap();
        assert_eq!(accept_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
