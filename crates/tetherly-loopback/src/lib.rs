// SPDX-License-Identifier: Apache-2.0 OR MIT
//! HTTP/SSE client for a node's **own** loopback UI API.
//!
//! Both binaries (`tetherly` and `tetherly-cli`) drive a running daemon through
//! `127.0.0.1:<ui_port>`, and the node's router tests use the same client. The
//! implementation used to exist twice — once here and once in the CLI — so a
//! fix to one copy silently left the other behind. It lives here now, with the
//! bounded-timeout policy that was missing from both copies: every network wait
//! has an explicit deadline, so a wedged or half-open daemon surfaces as a
//! `TimedOut` error instead of hanging the caller forever.
//!
//! Loopback only: the address is always `127.0.0.1` and the port is passed in.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::TcpStream;

/// Bound the lifetime of one file data stream.
/// Maximum bytes read from a single loopback HTTP response (32 MiB).
pub const MAX_LOOPBACK_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Deadline for establishing the loopback TCP connection itself.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Default deadline for a complete request/response exchange on a connected
/// socket. File-send POSTs use [`FILE_SEND_REQUEST_TIMEOUT`] because the daemon
/// hashes their source files before returning an offer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Client budget for routes that hash a source file before creating an offer.
/// The daemon route budget is 300 seconds, leaving one minute for the response
/// to reach the caller before its request deadline.
pub const FILE_SEND_REQUEST_TIMEOUT: Duration = Duration::from_secs(360);

/// Whether a request uses the large-file send budget. Keep this list aligned
/// with the daemon's file-send routes.
pub fn is_file_send_request(method: &str, path: &str) -> bool {
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    method.eq_ignore_ascii_case("POST")
        && matches!(
            path,
            "/api/v1/transfers"
                | "/api/v1/transfers/multi"
                | "/api/v1/transfers/batch"
                | "/api/v1/transfers/client"
        )
}

/// Per-request budget for shared loopback clients.
pub fn request_timeout_for(method: &str, path: &str) -> Duration {
    if is_file_send_request(method, path) {
        FILE_SEND_REQUEST_TIMEOUT
    } else {
        REQUEST_TIMEOUT
    }
}

/// Deadline for the SSE handshake (status line plus response headers).
pub const SSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Deadline for the next line of an established SSE stream.
///
/// The node pings every 15 s, so four missed pings means the stream is dead.
pub const SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

fn timed_out(what: &str, budget: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("loopback {what} did not complete within {budget:?}"),
    )
}

/// Split a raw HTTP response into `(status_code, body)`.
///
/// Binary safe: the body is located by the `\r\n\r\n` separator, never by
/// `String` conversion. A response without headers yields code `0` and an empty
/// body rather than an error, which is what the callers' status checks expect.
pub fn parse_http_response(buf: &[u8]) -> (u16, Vec<u8>) {
    let header_end = buf.windows(4).position(|w| w == b"\r\n\r\n");
    let (head_bytes, body_bytes) = match header_end {
        Some(pos) => (&buf[..pos], &buf[pos + 4..]),
        None => (buf, &[][..]),
    };
    let head_text = String::from_utf8_lossy(head_bytes);
    let code = head_text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (code, body_bytes.to_vec())
}

async fn connect(port: u16, connect_timeout: Duration) -> io::Result<TcpStream> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    match tokio::time::timeout(connect_timeout, TcpStream::connect(addr)).await {
        Ok(res) => res,
        Err(_) => Err(timed_out(
            &format!("connect to 127.0.0.1:{port}"),
            connect_timeout,
        )),
    }
}

/// One request/response exchange with explicit deadlines.
///
/// `body` is only sent for methods that carry one (`POST`, `PUT`). The server
/// always answers `Connection: close`, so `read_to_end` terminates on EOF.
async fn exchange(
    port: u16,
    head: String,
    body: Option<&[u8]>,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    let fut = async {
        let mut stream = connect(port, connect_timeout).await?;
        stream.write_all(head.as_bytes()).await?;
        if let Some(body) = body {
            stream.write_all(body).await?;
        }
        stream.flush().await?;
        let mut buf = Vec::new();
        (&mut stream)
            .take((MAX_LOOPBACK_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .await?;
        if buf.len() > MAX_LOOPBACK_RESPONSE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("loopback response exceeded {MAX_LOOPBACK_RESPONSE_BYTES} bytes"),
            ));
        }
        Ok::<_, io::Error>(parse_http_response(&buf))
    };
    match tokio::time::timeout(request_timeout, fut).await {
        Ok(res) => res,
        Err(_) => Err(timed_out(
            &format!("request to 127.0.0.1:{port}"),
            request_timeout,
        )),
    }
}

/// Process-wide API token attached to every request (`X-Tetherly-Token`).
///
/// The daemon sets it for its in-process clients right after minting it; the
/// CLI sets it at startup from `<data_dir>/api.token` when readable. Only the
/// node's privileged routes check it; everything else ignores the header.
static API_TOKEN: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Set (or clear) the token sent with every subsequent loopback request.
pub fn set_api_token(token: Option<String>) {
    *API_TOKEN.write().unwrap_or_else(|e| e.into_inner()) = token;
}

/// The token currently attached to loopback requests, if any.
pub fn api_token() -> Option<String> {
    API_TOKEN.read().unwrap_or_else(|e| e.into_inner()).clone()
}

static PORT_API_TOKENS: std::sync::RwLock<Vec<(u16, String)>> = std::sync::RwLock::new(Vec::new());

/// Register (or clear) the token for one specific daemon port. Takes priority over the
/// process-wide default, so one process can drive several daemons (tests, multi-node tools).
pub fn set_port_api_token(port: u16, token: Option<String>) {
    let mut map = PORT_API_TOKENS.write().unwrap_or_else(|e| e.into_inner());
    map.retain(|(p, _)| *p != port);
    if let Some(t) = token {
        map.push((port, t));
    }
}

/// Token to present to the daemon listening on `port`: per-port entry, else the default.
pub fn api_token_for(port: u16) -> Option<String> {
    let map = PORT_API_TOKENS.read().unwrap_or_else(|e| e.into_inner());
    map.iter()
        .find(|(p, _)| *p == port)
        .map(|(_, t)| t.clone())
        .or_else(api_token)
}

fn auth_line(token: Option<&str>) -> io::Result<String> {
    match token {
        Some(t) => {
            if t.contains(['\r', '\n', '\0']) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid control character in API token",
                ));
            }
            Ok(format!("X-Tetherly-Token: {t}\r\n"))
        }
        None => Ok(String::new()),
    }
}

fn body_head(method: &str, path: &str, body: &[u8], token: Option<&str>) -> io::Result<String> {
    Ok(format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        auth_line(token)?,
        body.len()
    ))
}

fn headless_head(method: &str, path: &str, token: Option<&str>) -> io::Result<String> {
    Ok(format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}Connection: close\r\n\r\n",
        auth_line(token)?
    ))
}

/// One request with an explicit token (`None` sends none), ignoring the
/// process-wide token. For callers juggling several nodes (tests) or a
/// token read from a non-default data dir.
pub async fn loopback_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    token: Option<&str>,
) -> io::Result<(u16, Vec<u8>)> {
    let head = match body {
        Some(b) => body_head(method, path, b, token)?,
        None => headless_head(method, path, token)?,
    };
    exchange(
        port,
        head,
        body,
        CONNECT_TIMEOUT,
        request_timeout_for(method, path),
    )
    .await
}

/// `GET` a path and return `(status, body)`.
pub async fn loopback_get(port: u16, path: &str) -> io::Result<(u16, Vec<u8>)> {
    exchange(
        port,
        headless_head("GET", path, api_token_for(port).as_deref())?,
        None,
        CONNECT_TIMEOUT,
        REQUEST_TIMEOUT,
    )
    .await
}

/// `DELETE` a path and return `(status, body)`.
pub async fn loopback_delete(port: u16, path: &str) -> io::Result<(u16, Vec<u8>)> {
    exchange(
        port,
        headless_head("DELETE", path, api_token_for(port).as_deref())?,
        None,
        CONNECT_TIMEOUT,
        REQUEST_TIMEOUT,
    )
    .await
}

/// `POST` a JSON body to a path and return `(status, body)`.
///
/// The response body is the only place a freshly minted PIN ever appears: it is
/// returned to the caller and never logged.
pub async fn loopback_post(port: u16, path: &str, body: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    exchange(
        port,
        body_head("POST", path, body, api_token_for(port).as_deref())?,
        Some(body),
        CONNECT_TIMEOUT,
        request_timeout_for("POST", path),
    )
    .await
}

/// `POST` with an explicit request deadline.
///
/// The default [`REQUEST_TIMEOUT`] is enough for in-memory-state routes, but
/// `POST /api/file/send` must hash the entire file on the daemon side before it
/// can answer (the transfer id is derived from the digest). For a 160 MiB file
/// on a saturated machine that legitimately exceeds 30 s, so callers that send
/// big payloads pass a wider budget here instead of failing with `TimedOut`.
pub async fn loopback_post_with_deadlines(
    port: u16,
    path: &str,
    body: &[u8],
    connect_timeout: Duration,
    request_timeout: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    exchange(
        port,
        body_head("POST", path, body, api_token_for(port).as_deref())?,
        Some(body),
        connect_timeout,
        request_timeout,
    )
    .await
}

/// `PUT` a JSON body to a path and return `(status, body)`.
pub async fn loopback_put(port: u16, path: &str, body: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    exchange(
        port,
        body_head("PUT", path, body, api_token_for(port).as_deref())?,
        Some(body),
        CONNECT_TIMEOUT,
        REQUEST_TIMEOUT,
    )
    .await
}

/// An active Server-Sent Events stream from a loopback UI endpoint.
pub struct SseStream {
    lines: Lines<BufReader<TcpStream>>,
    idle_timeout: Duration,
}

impl SseStream {
    /// Read the next event payload.
    ///
    /// Blank separator lines and comments (the node's `: ping` keep-alive) are
    /// skipped; each of them still refreshes the idle deadline, so a quiet
    /// stream stays open while a silent one fails. Returns `Ok(None)` on a
    /// clean close and `TimedOut` if nothing at all arrives within the idle
    /// deadline.
    pub async fn next_event(&mut self) -> io::Result<Option<String>> {
        loop {
            let line = match tokio::time::timeout(self.idle_timeout, self.lines.next_line()).await {
                Ok(res) => res?,
                Err(_) => return Err(timed_out("SSE event", self.idle_timeout)),
            };
            let Some(line) = line else {
                return Ok(None);
            };
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(':') {
                continue;
            }
            if let Some(payload) = trimmed.strip_prefix("data:") {
                return Ok(Some(payload.trim().to_string()));
            }
        }
    }

    /// Read the next v1 diagnostic event as its bare internal-event JSON
    /// (§216). A `diagnostic` envelope's `data` is `{kind, payload}`; this
    /// returns the `payload` object verbatim, so watchers that used to parse
    /// the retired `/api/events` stream's `{"kind":…,…}` frames keep their
    /// field-level parsing unchanged. Non-diagnostic frames (resource state,
    /// snapshot, invalidated) are skipped; malformed JSON is skipped too,
    /// matching the typed facades' drop-on-decode behavior.
    pub async fn next_diagnostic(&mut self) -> io::Result<Option<String>> {
        while let Some(raw) = self.next_event().await? {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            if v.get("type").and_then(|t| t.as_str()) != Some("diagnostic") {
                continue;
            }
            let Some(data) = v.get("data") else {
                continue;
            };
            if data.get("kind").and_then(|k| k.as_str()).is_some() {
                return Ok(Some(data.to_string()));
            }
        }
        Ok(None)
    }
}

async fn loopback_sse_connect_path_with_deadlines(
    port: u16,
    path: &str,
    handshake_timeout: Duration,
    idle_timeout: Duration,
) -> io::Result<SseStream> {
    let fut = async {
        let mut stream = connect(port, CONNECT_TIMEOUT).await?;
        let token = api_token_for(port);
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}Accept: text/event-stream\r\nConnection: keep-alive\r\n\r\n",
            auth_line(token.as_deref())?
        );
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;

        let mut lines = BufReader::new(stream).lines();
        let status_line = lines.next_line().await?.unwrap_or_default();
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(0);
        if !(200..300).contains(&status) {
            return Err(io::Error::other(format!(
                "SSE HTTP handshake failed: {status_line}"
            )));
        }
        let mut content_type = None;
        while let Some(header) = lines.next_line().await? {
            if header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.trim().eq_ignore_ascii_case("content-type") {
                    content_type = Some(value.trim().to_ascii_lowercase());
                }
            }
        }
        if !content_type
            .as_deref()
            .is_some_and(|value| value.starts_with("text/event-stream"))
        {
            return Err(io::Error::other(
                "SSE HTTP handshake requires Content-Type: text/event-stream",
            ));
        }
        Ok(SseStream {
            lines,
            idle_timeout,
        })
    };
    match tokio::time::timeout(handshake_timeout, fut).await {
        Ok(res) => res,
        Err(_) => Err(timed_out(
            &format!("SSE handshake with 127.0.0.1:{port}"),
            handshake_timeout,
        )),
    }
}

/// Open the v1 `/api/v1/events` resource stream with explicit deadlines.
pub async fn loopback_v1_events_connect_with_deadlines(
    port: u16,
    handshake_timeout: Duration,
    idle_timeout: Duration,
) -> io::Result<SseStream> {
    loopback_sse_connect_path_with_deadlines(
        port,
        "/api/v1/events",
        handshake_timeout,
        idle_timeout,
    )
    .await
}

/// Connect to a node's authenticated v1 resource event stream.
pub async fn loopback_v1_events_connect(port: u16) -> io::Result<SseStream> {
    loopback_v1_events_connect_with_deadlines(port, SSE_HANDSHAKE_TIMEOUT, SSE_IDLE_TIMEOUT).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn parses_status_and_body() {
        let raw = b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nhi";
        assert_eq!(parse_http_response(raw), (201, b"hi".to_vec()));
    }

    #[test]
    fn handles_empty_body_and_garbage() {
        assert_eq!(
            parse_http_response(b"HTTP/1.1 204 No Content\r\n\r\n"),
            (204, Vec::new())
        );
        // No header terminator at all: code 0, nothing that could be a body.
        assert_eq!(parse_http_response(b"nonsense"), (0, Vec::new()));
    }

    #[test]
    fn keeps_binary_bodies_intact() {
        let mut raw = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        raw.extend_from_slice(&[0x00, 0xff, 0x80]);
        assert_eq!(parse_http_response(&raw), (200, vec![0x00, 0xff, 0x80]));
    }

    #[test]
    fn file_send_routes_use_the_extended_request_budget() {
        for path in [
            "/api/v1/transfers",
            "/api/v1/transfers/multi?peer=device",
            "/api/v1/transfers/batch",
            "/api/v1/transfers/client",
        ] {
            assert!(is_file_send_request("POST", path));
            assert_eq!(request_timeout_for("POST", path), FILE_SEND_REQUEST_TIMEOUT);
        }
        assert!(!is_file_send_request("POST", "/api/v1/transfers/id/cancel"));
        assert_eq!(
            request_timeout_for("GET", "/api/v1/transfers"),
            REQUEST_TIMEOUT
        );
    }

    /// A peer that accepts the connection and then says nothing must surface as
    /// a timeout, not a hang. This is the regression the shared client exists
    /// for: both pre-extraction copies waited on `read_to_end` forever.
    #[tokio::test]
    async fn request_times_out_when_the_daemon_never_answers() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            // Hold the socket open without writing a response.
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(stream);
        });

        let err = exchange(
            port,
            headless_head("GET", "/api/health", None).unwrap(),
            None,
            Duration::from_secs(1),
            Duration::from_millis(100),
        )
        .await
        .expect_err("silent peer must not block the caller");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");

        accepted.abort();
    }

    /// The SSE handshake is bounded too: a server that accepts and stays silent
    /// fails instead of wedging the watch loop.
    #[tokio::test]
    async fn sse_handshake_times_out_on_silent_server() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let err = match loopback_v1_events_connect_with_deadlines(
            port,
            Duration::from_millis(100),
            Duration::from_millis(100),
        )
        .await
        {
            Ok(_) => panic!("silent SSE handshake must time out"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");

        accepted.abort();
    }

    /// A handshaken stream that then goes quiet fails on the idle deadline
    /// rather than blocking a watch loop forever.
    #[tokio::test]
    async fn sse_idle_stream_times_out() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Complete the handshake, then send nothing at all.
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let mut sse = loopback_v1_events_connect_with_deadlines(
            port,
            Duration::from_secs(1),
            Duration::from_millis(100),
        )
        .await
        .unwrap();
        let err = sse
            .next_event()
            .await
            .expect_err("silent stream must time out");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");

        server.abort();
    }

    /// Keep-alive comments and blank separators do not end the stream, and the
    /// payload after them is delivered stripped of the `data:` prefix.
    #[tokio::test]
    async fn sse_skips_comments_and_returns_payload() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                      : connected\n\n: ping\n\ndata: {\"kind\":\"x\"}\n\n",
                )
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        });

        let mut sse = loopback_v1_events_connect_with_deadlines(
            port,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(
            sse.next_event().await.unwrap().as_deref(),
            Some("{\"kind\":\"x\"}")
        );

        server.abort();
    }

    #[tokio::test]
    async fn sse_uses_v1_path_and_port_token() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        set_port_api_token(port, Some("port-token".into()));
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut chunk = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                req.extend_from_slice(&chunk[..n]);
            }
            let request = String::from_utf8(req).unwrap();
            assert!(
                request.starts_with("GET /api/v1/events HTTP/1.1\r\n"),
                "{request}"
            );
            assert!(
                request.contains("X-Tetherly-Token: port-token\r\n"),
                "{request}"
            );
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {}\n\n",
                )
                .await
                .unwrap();
        });

        let mut sse = loopback_v1_events_connect_with_deadlines(
            port,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(sse.next_event().await.unwrap().as_deref(), Some("{}"));
        server.await.unwrap();
        set_port_api_token(port, None);
    }

    #[tokio::test]
    async fn sse_rejects_success_with_wrong_content_type() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Windows sends RST when a socket closes with unread inbound data,
            // which would mask the response head with os error 10054. Consume
            // the request head first so the close is a clean FIN.
            let mut req = Vec::new();
            let mut chunk = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                req.extend_from_slice(&chunk[..n]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n")
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
        });

        let err = match loopback_v1_events_connect_with_deadlines(
            port,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .await
        {
            Ok(_) => panic!("non-SSE content type must fail the handshake"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("text/event-stream"), "{err}");
        server.await.unwrap();
    }

    #[test]
    fn request_heads_carry_the_api_token_only_when_known() {
        assert!(!body_head("POST", "/a", b"{}", None)
            .unwrap()
            .contains("X-Tetherly-Token"));
        assert!(!headless_head("GET", "/a", None)
            .unwrap()
            .contains("X-Tetherly-Token"));
        let h = body_head("POST", "/a", b"{}", Some("t0k")).unwrap();
        assert!(h.contains("\r\nX-Tetherly-Token: t0k\r\n"), "{h}");
        assert!(h.ends_with("\r\n\r\n"));
        let h = headless_head("DELETE", "/a", Some("t0k")).unwrap();
        assert!(h.contains("\r\nX-Tetherly-Token: t0k\r\n"), "{h}");
    }

    #[test]
    fn auth_line_rejects_crlf_and_nul_injection() {
        for bad in ["tok\r\nEvil: 1", "tok\nEvil: 1", "tok\0"] {
            let err = auth_line(Some(bad)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[tokio::test]
    async fn oversized_loopback_response_is_rejected() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut tmp = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&tmp[..n]);
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                MAX_LOOPBACK_RESPONSE_BYTES + 64
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let chunk = vec![b'a'; 64 * 1024];
            let mut sent = 0usize;
            while sent <= MAX_LOOPBACK_RESPONSE_BYTES {
                if stream.write_all(&chunk).await.is_err() {
                    break;
                }
                sent += chunk.len();
            }
            let _ = stream.shutdown().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let err = exchange(
            port,
            headless_head("GET", "/api/v1/health", None).unwrap(),
            None,
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        server.abort();
    }

    #[test]
    fn process_token_is_settable_and_clearable() {
        set_api_token(Some("abc".into()));
        assert_eq!(api_token().as_deref(), Some("abc"));
        set_api_token(None);
        assert_eq!(api_token(), None);
    }

    #[test]
    fn port_registered_token_wins_over_the_default() {
        set_port_api_token(40001, Some("node-a".into()));
        set_port_api_token(40002, Some("node-b".into()));
        assert_eq!(api_token_for(40001).as_deref(), Some("node-a"));
        assert_eq!(api_token_for(40002).as_deref(), Some("node-b"));
        set_port_api_token(40001, None);
        assert_ne!(api_token_for(40001).as_deref(), Some("node-a"));
        set_port_api_token(40002, None);
    }
}
