// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Self-hosted E2E blind TCP relay (`TRLY1` rendezvous protocol).
//!
//! Peers authenticate to each other end-to-end with Noise inside the relayed
//! TCP stream; the relay itself only parses bounded ASCII control lines to
//! pair a waiting host with an incoming dialer and then bridges raw bytes.

#![forbid(unsafe_code)]

use crate::codec::SessionRead;
use crate::error::NetError;
use crate::session::SessionIo;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore};
use tokio_rustls::client::TlsStream;
use tokio_rustls::server::TlsAcceptor;
use tokio_rustls::TlsConnector;
use tracing::{debug, warn};

pub const DEFAULT_RELAY_PORT: u16 = 45721;
pub const DEFAULT_RELAY_TLS_PORT: u16 = 45722;
pub const RELAY_MAX_LINE_BYTES: usize = 512;
pub const RELAY_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_HOST_READ_TIMEOUT: Duration = Duration::from_secs(60);
const RELAY_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

/// The transport boundary shared by the legacy TCP and TLS relay listeners.
///
/// The relay never interprets bytes after the bounded `TRLY1` control phase;
/// both transports therefore use the same admission, rendezvous, and bridge
/// implementation once they have been accepted.
trait RelayTransport: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T> RelayTransport for T where T: AsyncRead + AsyncWrite + Send + Unpin {}

type RelayIo = Box<dyn RelayTransport>;

/// A relay byte stream after transport selection.
///
/// Plaintext remains available for the legacy listener. TLS is selected only
/// by an explicit `relay+tls://` endpoint and never falls back to plaintext.
pub enum RelayStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl std::fmt::Debug for RelayStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plain(_) => f.debug_tuple("RelayStream::Plain").finish(),
            Self::Tls(_) => f.debug_tuple("RelayStream::Tls").finish(),
        }
    }
}

impl tokio::io::AsyncRead for RelayStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.as_mut().get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for RelayStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.as_mut().get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.as_mut().get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.as_mut().get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

impl SessionIo for RelayStream {
    fn configure_low_latency(&self) {
        match self {
            Self::Plain(stream) => crate::session::configure_low_latency_tcp(stream),
            Self::Tls(stream) => crate::session::configure_low_latency_tcp(stream.get_ref().0),
        }
    }

    fn into_session_parts(
        self,
    ) -> (
        Box<dyn SessionRead>,
        Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    ) {
        match self {
            Self::Plain(stream) => stream.into_session_parts(),
            Self::Tls(stream) => {
                let (reader, writer) = tokio::io::split(*stream);
                (Box::new(reader), Box::new(writer))
            }
        }
    }
}

/// Explicit transport selected by a relay endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayEndpoint {
    /// Legacy `host[:port]` endpoint. This remains plaintext for compatibility.
    Plain { address: String },
    /// Certificate-verified TLS endpoint selected by `relay+tls://`.
    Tls {
        address: String,
        /// DNS name or textual IP address used for certificate verification.
        server_name: String,
    },
}

impl RelayEndpoint {
    /// Parse a relay endpoint without implicitly selecting a transport.
    ///
    /// Legacy input is treated as plaintext. TLS requires the exact
    /// `relay+tls://` scheme; other URI schemes and URI paths are rejected.
    pub fn parse(input: &str) -> Result<Self, NetError> {
        if input.is_empty() || input.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(io_invalid_input("relay: endpoint contains whitespace"));
        }

        if let Some(authority) = input.strip_prefix("relay+tls://") {
            let (address, server_name) = parse_authority(authority, DEFAULT_RELAY_TLS_PORT)?;
            return Ok(Self::Tls {
                address,
                server_name,
            });
        }
        if input.contains("://") {
            return Err(io_invalid_input("relay: unsupported endpoint scheme"));
        }

        let (address, _) = parse_authority(input, DEFAULT_RELAY_PORT)?;
        Ok(Self::Plain { address })
    }

    pub fn address(&self) -> &str {
        match self {
            Self::Plain { address } | Self::Tls { address, .. } => address,
        }
    }

    pub fn transport_mode(&self) -> &'static str {
        match self {
            Self::Plain { .. } => "plain",
            Self::Tls { .. } => "tls",
        }
    }
}

/// Return `"plain"` or `"tls"` for a valid relay endpoint string.
pub fn endpoint_transport_mode(input: &str) -> Option<&'static str> {
    RelayEndpoint::parse(input)
        .ok()
        .map(|ep| ep.transport_mode())
}

/// Bounded failure categories for relay client/server TLS, auth, and I/O errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelayFailureCategory {
    TlsCertificate,
    TlsHandshake,
    TlsTimeout,
    AuthRejected,
    HostOffline,
    HostLimit,
    PendingLimit,
    Protocol,
    Timeout,
    Io,
}

impl RelayFailureCategory {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::TlsCertificate => "tls_certificate",
            Self::TlsHandshake => "tls_handshake",
            Self::TlsTimeout => "tls_timeout",
            Self::AuthRejected => "auth_rejected",
            Self::HostOffline => "host_offline",
            Self::HostLimit => "host_limit",
            Self::PendingLimit => "pending_limit",
            Self::Protocol => "protocol",
            Self::Timeout => "timeout",
            Self::Io => "io",
        }
    }
}

impl std::fmt::Display for RelayFailureCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classify a [`NetError`] produced by relay operations without leaking tokens.
pub fn classify_relay_error(err: &NetError) -> RelayFailureCategory {
    match err {
        NetError::Timeout => RelayFailureCategory::Timeout,
        NetError::Io(io_err) => {
            if io_err.kind() == std::io::ErrorKind::TimedOut {
                return classify_relay_error_msg(&io_err.to_string());
            }
            classify_relay_error_msg(&io_err.to_string())
        }
        other => classify_relay_error_msg(&other.to_string()),
    }
}

/// Classify a rustls, I/O, or relay protocol error message into a bounded category.
pub fn classify_relay_error_msg(msg: &str) -> RelayFailureCategory {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("certificate")
        || lower.contains("unknown issuer")
        || lower.contains("webpki")
        || lower.contains("self-signed")
        || lower.contains("not valid for name")
        || lower.contains("expired")
    {
        return RelayFailureCategory::TlsCertificate;
    }
    if lower.contains("tls") && (lower.contains("timeout") || lower.contains("timed out")) {
        return RelayFailureCategory::TlsTimeout;
    }
    if lower.contains("tls") || lower.contains("rustls") || lower.contains("handshake") {
        return RelayFailureCategory::TlsHandshake;
    }
    if lower.contains("bad_token")
        || lower.contains("authentication")
        || lower.contains("unauthorized")
    {
        return RelayFailureCategory::AuthRejected;
    }
    if lower.contains("host_offline") || lower.contains("host offline") {
        return RelayFailureCategory::HostOffline;
    }
    if lower.contains("host_limit") {
        return RelayFailureCategory::HostLimit;
    }
    if lower.contains("pending_limit") {
        return RelayFailureCategory::PendingLimit;
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return RelayFailureCategory::Timeout;
    }
    if lower.contains("malformed")
        || lower.contains("line_too_long")
        || lower.contains("unexpected")
        || lower.contains("unknown")
        || lower.contains("invalid")
        || lower.contains("eof")
        || lower.contains("unsupported endpoint scheme")
    {
        return RelayFailureCategory::Protocol;
    }
    RelayFailureCategory::Io
}

/// Build the production TLS client configuration from Mozilla's public root
/// program. The protocol list is deliberately TLS 1.3 only.
pub fn default_tls_client_config() -> Result<Arc<ClientConfig>, NetError> {
    static CACHE: std::sync::OnceLock<Result<Arc<ClientConfig>, String>> =
        std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            tls_client_config_with_roots(roots).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|msg| std::io::Error::other(msg.clone()).into())
}

/// Build a TLS 1.3-only client configuration from an explicit trust store.
///
/// The explicit-root form is used by local fixtures and private deployments;
/// it still uses rustls's standard DNS/IP verifier and does not expose a
/// custom-verifier or certificate-skip escape hatch.
pub fn tls_client_config_with_roots(roots: RootCertStore) -> Result<Arc<ClientConfig>, NetError> {
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(tls_error)?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Load a TLS 1.3-only relay server configuration from PEM files.
///
/// The certificate file must contain a non-empty certificate chain and the key
/// file must contain one supported private key. Parsing and key/cert mismatches
/// fail before a listener is started, so a partially configured relay cannot
/// accidentally expose an unauthenticated TLS endpoint.
pub fn load_tls_server_config(
    certificate_chain_path: impl AsRef<Path>,
    private_key_path: impl AsRef<Path>,
) -> Result<Arc<ServerConfig>, NetError> {
    let certificates: Vec<_> = CertificateDer::pem_file_iter(certificate_chain_path.as_ref())
        .map_err(pem_error)?
        .collect::<Result<_, _>>()
        .map_err(pem_error)?;
    if certificates.is_empty() {
        return Err(io_invalid_input("relay: certificate chain is empty"));
    }

    let mut key_iter =
        PrivateKeyDer::pem_file_iter(private_key_path.as_ref()).map_err(pem_error)?;
    let private_key = key_iter
        .next()
        .transpose()
        .map_err(pem_error)?
        .ok_or_else(|| io_invalid_input("relay: private key is missing"))?;
    if key_iter.next().transpose().map_err(pem_error)?.is_some() {
        return Err(io_invalid_input(
            "relay: private key file must contain exactly one private key",
        ));
    }

    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(tls_error)?
            .with_no_client_auth()
            .with_single_cert(certificates, private_key)
            .map_err(tls_error)?;
    Ok(Arc::new(config))
}

fn tls_error(error: impl std::fmt::Display) -> NetError {
    NetError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("relay TLS handshake failed: {error}"),
    ))
}

fn pem_error(error: rustls::pki_types::pem::Error) -> NetError {
    match error {
        rustls::pki_types::pem::Error::Io(error) => NetError::Io(error),
        error => NetError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("relay: invalid TLS PEM: {error}"),
        )),
    }
}

/// Connect to an explicitly selected `relay+tls://` endpoint.
///
/// The endpoint is parsed before any socket bytes are sent. A failed TLS
/// handshake returns immediately and never retries the legacy plaintext
/// transport, preserving the no-downgrade boundary.
pub async fn connect_relay_tls(
    endpoint: &str,
    config: Arc<ClientConfig>,
    timeout: Duration,
) -> Result<RelayStream, NetError> {
    let RelayEndpoint::Tls {
        address,
        server_name,
    } = RelayEndpoint::parse(endpoint)?
    else {
        return Err(io_invalid_input(
            "relay: TLS connector requires relay+tls:// endpoint",
        ));
    };
    let (stream, _) = connect_relay_tls_inner(&address, &server_name, config, timeout).await?;
    Ok(stream)
}

async fn connect_relay_tls_inner(
    address: &str,
    server_name: &str,
    config: Arc<ClientConfig>,
    timeout: Duration,
) -> Result<(RelayStream, SocketAddr), NetError> {
    let (stream, peer_addr) = connect_relay(address, timeout).await?;
    let name = ServerName::try_from(server_name.to_owned()).map_err(tls_error)?;
    let connector = TlsConnector::from(config);
    let tls = tokio::time::timeout(timeout, connector.connect(name, stream))
        .await
        .map_err(|_| NetError::Timeout)?
        .map_err(tls_error)?;
    Ok((RelayStream::Tls(Box::new(tls)), peer_addr))
}

async fn connect_relay_stream_with_config(
    endpoint: &str,
    timeout: Duration,
    tls_config: Option<Arc<ClientConfig>>,
) -> Result<(RelayStream, SocketAddr), NetError> {
    match RelayEndpoint::parse(endpoint)? {
        RelayEndpoint::Plain { address } => {
            let (stream, peer_addr) = connect_relay(&address, timeout).await?;
            Ok((RelayStream::Plain(stream), peer_addr))
        }
        RelayEndpoint::Tls {
            address,
            server_name,
        } => {
            let config = match tls_config {
                Some(config) => config,
                None => default_tls_client_config()?,
            };
            connect_relay_tls_inner(&address, &server_name, config, timeout).await
        }
    }
}

fn parse_authority(authority: &str, default_port: u16) -> Result<(String, String), NetError> {
    if authority.is_empty()
        || authority.contains('/')
        || authority.contains('?')
        || authority.contains('#')
        || authority.contains('@')
    {
        return Err(io_invalid_input("relay: malformed endpoint authority"));
    }

    let (host, port) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| io_invalid_input("relay: malformed bracketed IPv6 authority"))?;
        let host = &authority[1..close];
        if host.is_empty() || host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(io_invalid_input("relay: invalid IPv6 host"));
        }
        let rest = &authority[close + 1..];
        let port = if rest.is_empty() {
            default_port
        } else {
            let port = rest
                .strip_prefix(':')
                .ok_or_else(|| io_invalid_input("relay: malformed endpoint authority"))?;
            parse_port(port)?
        };
        (host.to_string(), port)
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => (host, parse_port(port)?),
            Some(_) => return Err(io_invalid_input("relay: IPv6 addresses must use brackets")),
            None => (authority, default_port),
        };
        if host.is_empty()
            || host
                .chars()
                .any(|c| c.is_ascii_control() || matches!(c, '[' | ']' | '/' | '?' | '#'))
        {
            return Err(io_invalid_input("relay: invalid relay host"));
        }
        (host.to_string(), port)
    };

    let address = if host_is_ipv6(&host) {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    Ok((address, host))
}

fn parse_port(port: &str) -> Result<u16, NetError> {
    let value = port
        .parse::<u16>()
        .map_err(|_| io_invalid_input("relay: invalid port"))?;
    if value == 0 {
        return Err(io_invalid_input("relay: port must be between 1 and 65535"));
    }
    Ok(value)
}

fn host_is_ipv6(host: &str) -> bool {
    host.parse::<std::net::Ipv6Addr>().is_ok()
}

/// Compute the recommended host control-channel read timeout (`3 * ping_interval`,
/// floored at 30 seconds) so silent NAT/firewall blackholes are detected cleanly.
pub fn host_read_timeout_for_ping(ping_interval: Duration) -> Duration {
    ping_interval.saturating_mul(3).max(Duration::from_secs(30))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayChannel {
    Control,
    File,
    Input,
    Screen,
}

impl RelayChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::File => "file",
            Self::Input => "input",
            Self::Screen => "screen",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "control" => Some(Self::Control),
            "file" => Some(Self::File),
            "input" => Some(Self::Input),
            "screen" => Some(Self::Screen),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RelayServerConfig {
    pub token: Option<String>,
    pub max_pending_per_host: usize,
    pub max_connections: usize,
    pub max_hosts: usize,
    pub rendezvous_ttl: Duration,
    pub ping_interval: Duration,
    pub idle_tunnel_timeout: Duration,
}

impl Default for RelayServerConfig {
    fn default() -> Self {
        Self {
            token: None,
            max_pending_per_host: 32,
            max_connections: 4096,
            max_hosts: 1024,
            rendezvous_ttl: Duration::from_secs(15),
            ping_interval: Duration::from_secs(20),
            idle_tunnel_timeout: Duration::from_secs(300),
        }
    }
}

/// Atomic runtime metrics exposed by the blind relay server.
#[derive(Debug, Default)]
pub struct RelayServerStats {
    pub active_hosts: AtomicU64,
    pub active_hosts_plain: AtomicU64,
    pub active_hosts_tls: AtomicU64,
    pub active_tunnels: AtomicU64,
    pub active_tunnels_plain: AtomicU64,
    pub active_tunnels_tls: AtomicU64,
    pub total_tunnels: AtomicU64,
    pub bytes_relayed: AtomicU64,
    pub auth_rejections: AtomicU64,
    pub tls_handshake_failures: AtomicU64,
    pub tls_handshake_timeouts: AtomicU64,
    pub conn_limit_drops: AtomicU64,
}

/// Host control channel connected to a relay server.
pub struct RelayHostControl {
    stream: RelayStream,
    read_timeout: Duration,
    read_buf: Vec<u8>,
}

impl RelayHostControl {
    /// Override the control-channel read timeout (builder style).
    pub fn with_read_timeout(mut self, timeout: Duration) -> Self {
        self.set_read_timeout(timeout);
        self
    }

    /// Update the control-channel read timeout used by [`Self::next_incoming`].
    pub fn set_read_timeout(&mut self, timeout: Duration) {
        self.read_timeout = timeout.max(Duration::from_millis(1));
    }

    /// Current control-channel read timeout.
    pub fn read_timeout(&self) -> Duration {
        self.read_timeout
    }

    /// Wait for the next incoming rendezvous from the relay, transparently
    /// answering server `TRLY1 PING` heartbeats with `TRLY1 PONG`.
    ///
    /// Times out with [`NetError::Timeout`] if no line arrives within
    /// `self.read_timeout` (default `60s`, i.e. `3 * ping_interval` >= 30s)
    /// so silent NAT/firewall blackholes trigger reconnect instead of hanging.
    pub async fn next_incoming(&mut self) -> Result<(String, RelayChannel), NetError> {
        loop {
            let line = tokio::time::timeout(
                self.read_timeout,
                read_line_into_buf(&mut self.stream, &mut self.read_buf),
            )
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(line_err_to_net)?;
            let parts: Vec<&str> = line.split(' ').collect();
            match parts.as_slice() {
                ["TRLY1", "PING"] => {
                    write_line_timeout(&mut self.stream, b"TRLY1 PONG\n", RELAY_HANDSHAKE_TIMEOUT)
                        .await?;
                }
                ["TRLY1", "INCOMING", rendezvous_id, channel_str] => {
                    if !is_valid_field(rendezvous_id) {
                        return Err(io_invalid_data("relay: invalid rendezvous_id"));
                    }
                    let channel = RelayChannel::parse(channel_str)
                        .ok_or_else(|| io_invalid_data("relay: unknown channel"))?;
                    return Ok(((*rendezvous_id).to_string(), channel));
                }
                ["TRLY1", "ERR", reason] => {
                    return Err(relay_err_to_net(reason));
                }
                _ => {
                    return Err(io_invalid_data("relay: unexpected server control line"));
                }
            }
        }
    }
}

#[derive(Debug)]
enum LineReadError {
    TooLong,
    Eof,
    InvalidLine,
    Io(std::io::Error),
}

fn line_err_to_net(err: LineReadError) -> NetError {
    match err {
        LineReadError::TooLong => NetError::TooLarge,
        LineReadError::Eof => NetError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "relay connection closed",
        )),
        LineReadError::InvalidLine => io_invalid_data("relay: malformed control line"),
        LineReadError::Io(e) => NetError::Io(e),
    }
}

fn io_invalid_data(msg: &'static str) -> NetError {
    NetError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
}

fn io_invalid_input(msg: &'static str) -> NetError {
    NetError::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, msg))
}

fn relay_err_to_net(reason: &str) -> NetError {
    let kind = match reason {
        "bad_token" => std::io::ErrorKind::PermissionDenied,
        "host_offline" | "unknown_rendezvous" => std::io::ErrorKind::ConnectionRefused,
        "pending_limit" | "server_busy" | "host_limit" => std::io::ErrorKind::WouldBlock,
        "timeout" => return NetError::Timeout,
        _ => std::io::ErrorKind::InvalidData,
    };
    NetError::Io(std::io::Error::new(kind, format!("relay error: {reason}")))
}

/// Constant-time slice comparison.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_valid_field(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_graphic())
}

fn format_token_field(token: Option<&str>) -> Result<&str, NetError> {
    match token.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => {
            if !is_valid_field(t) || t == "-" {
                return Err(io_invalid_input("relay: invalid token format"));
            }
            Ok(t)
        }
        None => Ok("-"),
    }
}

fn verify_token(expected: Option<&str>, presented: &str) -> bool {
    match expected.map(str::trim).filter(|s| !s.is_empty()) {
        Some(exp) => presented != "-" && ct_eq(exp.as_bytes(), presented.as_bytes()),
        None => true,
    }
}

/// Read a single `\n`-terminated ASCII control line up to `RELAY_MAX_LINE_BYTES`
/// into caller-owned `buf` without consuming any bytes beyond `\n` from `stream`.
///
/// Retaining partial bytes in `buf` makes this helper cancel-safe across
/// `tokio::select!` branches and timeouts.
async fn read_line_into_buf<R>(stream: &mut R, buf: &mut Vec<u8>) -> Result<String, LineReadError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    // Reading one byte at a time keeps the exact old contract that no bytes
    // after the newline are consumed.  This is required for TLS streams,
    // which do not expose `TcpStream::peek`, and control lines are bounded to
    // 512 bytes so the cost is limited to the handshake/control path.
    loop {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if pos >= RELAY_MAX_LINE_BYTES {
                buf.drain(..=pos);
                return Err(LineReadError::TooLong);
            }
            let line_bytes: Vec<u8> = buf.drain(..=pos).collect();
            return parse_control_line(line_bytes);
        }
        if buf.len() >= RELAY_MAX_LINE_BYTES {
            buf.clear();
            return Err(LineReadError::TooLong);
        }
        let mut byte = [0u8; 1];
        match stream.read(&mut byte).await {
            Ok(0) => return Err(LineReadError::Eof),
            Ok(_) => buf.push(byte[0]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(LineReadError::Io(error)),
        }
    }
}

fn parse_control_line(mut line: Vec<u8>) -> Result<String, LineReadError> {
    if line.ends_with(b"\n") {
        line.pop();
    }
    if line.ends_with(b"\r") {
        line.pop();
    }
    if line
        .iter()
        .any(|&b| b == b'\r' || b == 0 || !b.is_ascii() || b.is_ascii_control())
    {
        return Err(LineReadError::InvalidLine);
    }
    String::from_utf8(line).map_err(|_| LineReadError::InvalidLine)
}

/// Read a single `\n`-terminated ASCII control line up to `RELAY_MAX_LINE_BYTES`
/// without consuming any bytes beyond `\n` from `stream`.
async fn read_line_bounded<R>(stream: &mut R) -> Result<String, LineReadError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let mut buf = Vec::with_capacity(64);
    read_line_into_buf(stream, &mut buf).await
}

async fn write_line_timeout<W>(
    stream: &mut W,
    bytes: &[u8],
    timeout: Duration,
) -> Result<(), NetError>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    tokio::time::timeout(timeout, async {
        stream.write_all(bytes).await?;
        stream.flush().await?;
        Ok::<(), std::io::Error>(())
    })
    .await
    .map_err(|_| NetError::Timeout)?
    .map_err(NetError::Io)
}

fn generate_rendezvous_id() -> Result<String, NetError> {
    let mut raw = [0u8; 16];
    tetherly_crypto::fill_random(&mut raw)?;
    let mut out = String::with_capacity(32);
    for b in &raw {
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn normalize_relay_addr(addr: &str) -> Result<String, NetError> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return Err(io_invalid_input("relay: empty address"));
    }
    if trimmed.parse::<SocketAddr>().is_ok() {
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with('[') {
        if trimmed.ends_with(']') {
            return Ok(format!("{trimmed}:{DEFAULT_RELAY_PORT}"));
        }
        return Ok(trimmed.to_string());
    }
    if trimmed.contains(':') {
        if trimmed.parse::<std::net::Ipv6Addr>().is_ok() {
            return Ok(format!("[{trimmed}]:{DEFAULT_RELAY_PORT}"));
        }
        return Ok(trimmed.to_string());
    }
    Ok(format!("{trimmed}:{DEFAULT_RELAY_PORT}"))
}

async fn connect_relay(
    relay_addr: &str,
    timeout: Duration,
) -> Result<(TcpStream, SocketAddr), NetError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let normalized = normalize_relay_addr(relay_addr)?;
    let addrs: Vec<SocketAddr> =
        tokio::time::timeout(timeout, tokio::net::lookup_host(&normalized))
            .await
            .map_err(|_| NetError::Timeout)??
            .collect();
    if addrs.is_empty() {
        return Err(NetError::Io(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "relay address resolved to no sockets",
        )));
    }
    let total = addrs.len();
    let mut last_err = None;
    for (idx, addr) in addrs.into_iter().enumerate() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(NetError::Timeout);
        }
        // Bound per-address connect so an unreachable AAAA record never
        // consumes the entire handshake budget before IPv4 is tried.
        let step_timeout = if idx + 1 < total {
            Duration::from_secs(3)
                .min((remaining / 2).max(Duration::from_millis(250)))
                .min(remaining)
        } else {
            Duration::from_secs(3).min(remaining)
        };
        match tokio::time::timeout(step_timeout, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok((stream, addr));
            }
            Ok(Err(e)) => last_err = Some(e),
            Err(_) => {
                last_err = Some(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "relay address connect timed out",
                ));
            }
        }
    }
    Err(NetError::Io(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "connect failed")
    })))
}

/// Dial a remote registered `target_device_id` on `channel` via `relay_addr`.
pub async fn relay_dial(
    relay_addr: &str,
    target_device_id: &str,
    channel: RelayChannel,
    token: Option<&str>,
    timeout: Duration,
) -> Result<(RelayStream, SocketAddr), NetError> {
    relay_dial_inner(relay_addr, target_device_id, channel, token, timeout, None).await
}

/// Dial a remote registered `target_device_id` on `channel` via an explicit
/// `relay+tls://` endpoint using a caller-supplied [`ClientConfig`].
pub async fn relay_dial_with_tls_config(
    relay_addr: &str,
    target_device_id: &str,
    channel: RelayChannel,
    token: Option<&str>,
    timeout: Duration,
    tls_config: Arc<ClientConfig>,
) -> Result<(RelayStream, SocketAddr), NetError> {
    relay_dial_inner(
        relay_addr,
        target_device_id,
        channel,
        token,
        timeout,
        Some(tls_config),
    )
    .await
}

async fn relay_dial_inner(
    relay_addr: &str,
    target_device_id: &str,
    channel: RelayChannel,
    token: Option<&str>,
    timeout: Duration,
    tls_config: Option<Arc<ClientConfig>>,
) -> Result<(RelayStream, SocketAddr), NetError> {
    if !is_valid_field(target_device_id) {
        return Err(io_invalid_input("relay: invalid target_device_id"));
    }
    let tok = format_token_field(token)?.to_string();
    let target = target_device_id.to_string();

    tokio::time::timeout(timeout, async move {
        let (mut stream, peer_addr) =
            connect_relay_stream_with_config(relay_addr, timeout, tls_config).await?;
        let req = format!("TRLY1 DIAL {target} {} {tok}\n", channel.as_str());
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;
        let resp = read_line_bounded(&mut stream)
            .await
            .map_err(line_err_to_net)?;
        if resp == "TRLY1 OK" {
            return Ok((stream, peer_addr));
        }
        if let Some(reason) = resp.strip_prefix("TRLY1 ERR ") {
            return Err(relay_err_to_net(reason.trim()));
        }
        Err(io_invalid_data("relay: unexpected dial response"))
    })
    .await
    .map_err(|_| NetError::Timeout)?
}

/// Register the local host `device_id` on `relay_addr` and return its control channel.
pub async fn relay_register(
    relay_addr: &str,
    device_id: &str,
    token: Option<&str>,
    timeout: Duration,
) -> Result<RelayHostControl, NetError> {
    relay_register_inner(relay_addr, device_id, token, timeout, None).await
}

#[cfg(test)]
async fn relay_register_with_tls_config(
    relay_addr: &str,
    device_id: &str,
    token: Option<&str>,
    timeout: Duration,
    tls_config: Arc<ClientConfig>,
) -> Result<RelayHostControl, NetError> {
    relay_register_inner(relay_addr, device_id, token, timeout, Some(tls_config)).await
}

async fn relay_register_inner(
    relay_addr: &str,
    device_id: &str,
    token: Option<&str>,
    timeout: Duration,
    tls_config: Option<Arc<ClientConfig>>,
) -> Result<RelayHostControl, NetError> {
    if !is_valid_field(device_id) {
        return Err(io_invalid_input("relay: invalid device_id"));
    }
    let tok = format_token_field(token)?.to_string();
    let dev = device_id.to_string();

    tokio::time::timeout(timeout, async move {
        let (mut stream, _) =
            connect_relay_stream_with_config(relay_addr, timeout, tls_config).await?;
        let req = format!("TRLY1 REGISTER {dev} {tok}\n");
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;
        let resp = read_line_bounded(&mut stream)
            .await
            .map_err(line_err_to_net)?;
        if resp == "TRLY1 REGISTERED" {
            return Ok(RelayHostControl {
                stream,
                read_timeout: DEFAULT_HOST_READ_TIMEOUT,
                read_buf: Vec::with_capacity(64),
            });
        }
        if let Some(reason) = resp.strip_prefix("TRLY1 ERR ") {
            return Err(relay_err_to_net(reason.trim()));
        }
        Err(io_invalid_data("relay: unexpected register response"))
    })
    .await
    .map_err(|_| NetError::Timeout)?
}

/// Open a data socket to `relay_addr` claiming an incoming `rendezvous_id`.
pub async fn relay_accept(
    relay_addr: &str,
    rendezvous_id: &str,
    token: Option<&str>,
    timeout: Duration,
) -> Result<RelayStream, NetError> {
    relay_accept_inner(relay_addr, rendezvous_id, token, timeout, None).await
}

#[cfg(test)]
async fn relay_accept_with_tls_config(
    relay_addr: &str,
    rendezvous_id: &str,
    token: Option<&str>,
    timeout: Duration,
    tls_config: Arc<ClientConfig>,
) -> Result<RelayStream, NetError> {
    relay_accept_inner(relay_addr, rendezvous_id, token, timeout, Some(tls_config)).await
}

async fn relay_accept_inner(
    relay_addr: &str,
    rendezvous_id: &str,
    token: Option<&str>,
    timeout: Duration,
    tls_config: Option<Arc<ClientConfig>>,
) -> Result<RelayStream, NetError> {
    if !is_valid_field(rendezvous_id) {
        return Err(io_invalid_input("relay: invalid rendezvous_id"));
    }
    let tok = format_token_field(token)?.to_string();
    let rdv = rendezvous_id.to_string();

    tokio::time::timeout(timeout, async move {
        let (mut stream, _) =
            connect_relay_stream_with_config(relay_addr, timeout, tls_config).await?;
        let req = format!("TRLY1 ACCEPT {rdv} {tok}\n");
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;
        let resp = read_line_bounded(&mut stream)
            .await
            .map_err(line_err_to_net)?;
        if resp == "TRLY1 OK" {
            return Ok(stream);
        }
        if let Some(reason) = resp.strip_prefix("TRLY1 ERR ") {
            return Err(relay_err_to_net(reason.trim()));
        }
        Err(io_invalid_data("relay: unexpected accept response"))
    })
    .await
    .map_err(|_| NetError::Timeout)?
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelayTransportKind {
    Plain,
    Tls,
}

struct HostEntry {
    conn_id: u64,
    transport: RelayTransportKind,
    tx: mpsc::Sender<String>,
}

struct PendingRendezvous {
    host_device_id: String,
    tx: oneshot::Sender<RelayIo>,
}

struct RelayState {
    cfg: RelayServerConfig,
    stats: Arc<RelayServerStats>,
    conn_semaphore: Arc<Semaphore>,
    /// Dedicated pre-auth admission cap (TLS + initial `TRLY1` line) so
    /// unauthenticated slowloris sockets cannot exhaust `conn_semaphore`.
    preauth_semaphore: Arc<Semaphore>,
    /// Bounded pre-auth headroom allowing `TRLY1 ACCEPT` sockets to complete
    /// handshake when `conn_semaphore` is saturated by pending `DIAL`s that
    /// already pre-reserved their partner `ACCEPT` permits.
    accept_preauth_semaphore: Arc<Semaphore>,
    next_conn_id: AtomicU64,
    hosts: Mutex<HashMap<String, HostEntry>>,
    pending: Mutex<HashMap<String, PendingRendezvous>>,
}

struct AdmittedPermit {
    conn_permit: Option<OwnedSemaphorePermit>,
    preauth_permit: OwnedSemaphorePermit,
}

fn try_admit_connection(state: &RelayState) -> Option<AdmittedPermit> {
    if let Ok(conn_permit) = state.conn_semaphore.clone().try_acquire_owned() {
        if let Ok(preauth_permit) = state.preauth_semaphore.clone().try_acquire_owned() {
            return Some(AdmittedPermit {
                conn_permit: Some(conn_permit),
                preauth_permit,
            });
        }
        drop(conn_permit);
        // Pre-auth slowloris cap saturated, but if a host ACCEPT is expected
        // for an active pending rendezvous, allow bounded accept-only admission.
        let has_pending = !state.pending.lock().expect("relay pending").is_empty();
        if has_pending {
            if let Ok(preauth_permit) = state.accept_preauth_semaphore.clone().try_acquire_owned() {
                return Some(AdmittedPermit {
                    conn_permit: None,
                    preauth_permit,
                });
            }
        }
        return None;
    }

    // `conn_semaphore` has 0 free permits. If there is a pending rendezvous,
    // its `DIAL` already pre-reserved the partner `ACCEPT` permit, so admit a
    // bounded pre-auth handshake strictly to receive `TRLY1 ACCEPT`.
    let has_pending = !state.pending.lock().expect("relay pending").is_empty();
    if has_pending {
        if let Ok(preauth_permit) = state.accept_preauth_semaphore.clone().try_acquire_owned() {
            return Some(AdmittedPermit {
                conn_permit: None,
                preauth_permit,
            });
        }
    }
    None
}

struct PendingGuard {
    state: Arc<RelayState>,
    rendezvous_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.state
            .pending
            .lock()
            .expect("relay pending")
            .remove(&self.rendezvous_id);
    }
}

/// Run the self-hosted `TRLY1` blind relay server until `shutdown` signals `true`.
pub async fn run_relay_server(
    listener: TcpListener,
    cfg: RelayServerConfig,
    shutdown: watch::Receiver<bool>,
) -> Result<(), NetError> {
    run_relay_server_with_stats(
        listener,
        cfg,
        shutdown,
        Arc::new(RelayServerStats::default()),
    )
    .await
}

/// Run the self-hosted `TRLY1` blind relay server with shared [`RelayServerStats`]
/// metrics until `shutdown` signals `true`, cancelling and draining active tunnel
/// tasks cleanly on exit.
pub async fn run_relay_server_with_stats(
    listener: TcpListener,
    cfg: RelayServerConfig,
    shutdown: watch::Receiver<bool>,
    stats: Arc<RelayServerStats>,
) -> Result<(), NetError> {
    run_relay_server_with_tls(listener, None, cfg, shutdown, stats).await
}

fn configure_accepted_relay_tcp(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
}

/// Run the relay with the legacy plaintext listener and an optional explicit
/// TLS listener. Both listeners share the same host table, pending rendezvous
/// map, connection semaphore, metrics, shutdown signal, and bridge logic.
///
/// TLS handshake failures close only the affected TLS connection. They do not
/// retry on the plaintext listener and do not stop accepting legacy clients.
pub async fn run_relay_server_with_tls(
    listener: TcpListener,
    tls_listener: Option<(TcpListener, Arc<rustls::ServerConfig>)>,
    cfg: RelayServerConfig,
    mut shutdown: watch::Receiver<bool>,
    stats: Arc<RelayServerStats>,
) -> Result<(), NetError> {
    if let Some((tls_listener, _)) = tls_listener.as_ref() {
        let plain_addr = listener.local_addr().map_err(NetError::Io)?;
        let tls_addr = tls_listener.local_addr().map_err(NetError::Io)?;
        if plain_addr == tls_addr {
            return Err(io_invalid_input(
                "relay: TLS listener must use a different address than the plaintext listener",
            ));
        }
    }

    let max_conns = cfg.max_connections.max(1);
    let preauth_limit = if max_conns >= 4 {
        (max_conns / 2).clamp(1, 256)
    } else {
        max_conns
    };
    let accept_preauth_limit = max_conns.clamp(1, 64);
    let state = Arc::new(RelayState {
        cfg,
        stats,
        conn_semaphore: Arc::new(Semaphore::new(max_conns)),
        preauth_semaphore: Arc::new(Semaphore::new(preauth_limit)),
        accept_preauth_semaphore: Arc::new(Semaphore::new(accept_preauth_limit)),
        next_conn_id: AtomicU64::new(1),
        hosts: Mutex::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
    });
    let tls_acceptor = tls_listener
        .as_ref()
        .map(|(_, config)| TlsAcceptor::from(config.clone()));
    let mut tls_listener = tls_listener.map(|(listener, _)| listener);
    let mut tasks = tokio::task::JoinSet::new();

    loop {
        if *shutdown.borrow() {
            break;
        }
        while tasks.try_join_next().is_some() {}
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {}
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer_addr)) => {
                        let Some(admitted) = try_admit_connection(&state) else {
                            // Drop excess plaintext connections promptly instead of
                            // queueing unbounded rejection tasks or stalling the accept loop.
                            state
                                .stats
                                .conn_limit_drops
                                .fetch_add(1, Ordering::Relaxed);
                            drop(stream);
                            continue;
                        };
                        configure_accepted_relay_tcp(&stream);
                        let state = state.clone();
                        let stop = shutdown.clone();
                        tasks.spawn(async move {
                            handle_client(
                                Box::new(stream),
                                peer_addr,
                                RelayTransportKind::Plain,
                                state,
                                stop,
                                admitted,
                            )
                            .await;
                        });
                    }
                    Err(e) => {
                        warn!(%e, "relay accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            },
            accepted = async {
                match tls_listener.as_mut() {
                    Some(listener) => listener.accept().await.map(Some),
                    None => std::future::pending::<Result<Option<(TcpStream, SocketAddr)>, std::io::Error>>().await,
                }
            } => {
                match accepted {
                    Ok(Some((stream, peer_addr))) => {
                        let Some(admitted) = try_admit_connection(&state) else {
                            // A TLS client cannot receive a TRLY1 error until
                            // the handshake completes; closing here preserves
                            // the same connection admission limit.
                            state
                                .stats
                                .conn_limit_drops
                                .fetch_add(1, Ordering::Relaxed);
                            drop(stream);
                            continue;
                        };
                        configure_accepted_relay_tcp(&stream);
                        let Some(acceptor) = tls_acceptor.clone() else {
                            drop(admitted);
                            drop(stream);
                            continue;
                        };
                        let state = state.clone();
                        let stop = shutdown.clone();
                        tasks.spawn(async move {
                            let tls = match tokio::time::timeout(
                                RELAY_HANDSHAKE_TIMEOUT,
                                acceptor.accept(stream),
                            )
                            .await
                            {
                                Ok(Ok(stream)) => stream,
                                Ok(Err(e)) => {
                                    let category = classify_relay_error_msg(&e.to_string());
                                    state
                                        .stats
                                        .tls_handshake_failures
                                        .fetch_add(1, Ordering::Relaxed);
                                    warn!(
                                        %peer_addr,
                                        category = category.as_str(),
                                        error = %e,
                                        "relay TLS handshake failed"
                                    );
                                    return;
                                }
                                Err(_) => {
                                    state
                                        .stats
                                        .tls_handshake_timeouts
                                        .fetch_add(1, Ordering::Relaxed);
                                    warn!(
                                        %peer_addr,
                                        category = RelayFailureCategory::TlsTimeout.as_str(),
                                        "relay TLS handshake timed out"
                                    );
                                    return;
                                }
                            };
                            handle_client(
                                Box::new(tls),
                                peer_addr,
                                RelayTransportKind::Tls,
                                state,
                                stop,
                                admitted,
                            )
                            .await;
                        });
                    }
                    Err(e) => {
                        warn!(%e, "relay TLS accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    Ok(None) => unreachable!("TLS accept future is pending when listener is absent"),
                }
            }
        }
    }

    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}

async fn wait_shutdown(shutdown: &mut watch::Receiver<bool>) {
    loop {
        if *shutdown.borrow() {
            return;
        }
        if shutdown.changed().await.is_err() {
            return;
        }
    }
}

async fn send_err(stream: &mut RelayIo, reason: &str) {
    let line = format!("TRLY1 ERR {reason}\n");
    if write_line_timeout(stream, line.as_bytes(), RELAY_HANDSHAKE_TIMEOUT)
        .await
        .is_ok()
    {
        let _ = tokio::time::timeout(RELAY_SHUTDOWN_TIMEOUT, stream.shutdown()).await;
    }
}

async fn handle_client(
    mut stream: RelayIo,
    peer_addr: SocketAddr,
    transport: RelayTransportKind,
    state: Arc<RelayState>,
    mut shutdown: watch::Receiver<bool>,
    admitted: AdmittedPermit,
) {
    let AdmittedPermit {
        conn_permit,
        preauth_permit,
    } = admitted;
    let line = tokio::select! {
        _ = wait_shutdown(&mut shutdown) => return,
        res = tokio::time::timeout(RELAY_HANDSHAKE_TIMEOUT, read_line_bounded(&mut stream)) => {
            match res {
                Ok(Ok(l)) => l,
                Ok(Err(LineReadError::TooLong)) => {
                    send_err(&mut stream, "line_too_long").await;
                    return;
                }
                Ok(Err(LineReadError::InvalidLine)) => {
                    send_err(&mut stream, "malformed").await;
                    return;
                }
                Ok(Err(LineReadError::Eof | LineReadError::Io(_))) | Err(_) => return,
            }
        }
    };
    // Initial handshake line parsed: release pre-auth slot immediately.
    drop(preauth_permit);

    let parts: Vec<&str> = line.split(' ').collect();
    match parts.as_slice() {
        ["TRLY1", "REGISTER", device_id, token_or_dash] => {
            if !is_valid_field(device_id) || !is_valid_field(token_or_dash) {
                send_err(&mut stream, "malformed").await;
                return;
            }
            if !verify_token(state.cfg.token.as_deref(), token_or_dash) {
                state.stats.auth_rejections.fetch_add(1, Ordering::Relaxed);
                send_err(&mut stream, "bad_token").await;
                return;
            }
            let Some(permit) =
                conn_permit.or_else(|| state.conn_semaphore.clone().try_acquire_owned().ok())
            else {
                send_err(&mut stream, "server_busy").await;
                return;
            };
            let _permit = permit;
            handle_host_register(stream, (*device_id).to_string(), transport, state, shutdown)
                .await;
        }
        ["TRLY1", "DIAL", target_device_id, channel_str, token_or_dash] => {
            let Some(channel) = RelayChannel::parse(channel_str) else {
                send_err(&mut stream, "malformed").await;
                return;
            };
            if !is_valid_field(target_device_id) || !is_valid_field(token_or_dash) {
                send_err(&mut stream, "malformed").await;
                return;
            }
            if !verify_token(state.cfg.token.as_deref(), token_or_dash) {
                state.stats.auth_rejections.fetch_add(1, Ordering::Relaxed);
                send_err(&mut stream, "bad_token").await;
                return;
            }
            let Some(dial_permit) =
                conn_permit.or_else(|| state.conn_semaphore.clone().try_acquire_owned().ok())
            else {
                send_err(&mut stream, "server_busy").await;
                return;
            };
            // Reserve the partner `ACCEPT` permit upfront so pending `DIAL`s can
            // never exhaust `conn_semaphore` and self-deadlock their own `ACCEPT`.
            let Ok(accept_permit) = state.conn_semaphore.clone().try_acquire_owned() else {
                drop(dial_permit);
                send_err(&mut stream, "server_busy").await;
                return;
            };
            let _permits = (dial_permit, accept_permit);
            handle_dial(
                stream,
                peer_addr,
                transport,
                (*target_device_id).to_string(),
                channel,
                state,
                shutdown,
            )
            .await;
        }
        ["TRLY1", "ACCEPT", rendezvous_id, token_or_dash] => {
            if !is_valid_field(rendezvous_id) || !is_valid_field(token_or_dash) {
                send_err(&mut stream, "malformed").await;
                return;
            }
            if !verify_token(state.cfg.token.as_deref(), token_or_dash) {
                state.stats.auth_rejections.fetch_add(1, Ordering::Relaxed);
                send_err(&mut stream, "bad_token").await;
                return;
            }
            let entry = state
                .pending
                .lock()
                .expect("relay pending")
                .remove(*rendezvous_id);
            let Some(pending) = entry else {
                send_err(&mut stream, "unknown_rendezvous").await;
                return;
            };
            // `handle_dial` already holds both tunnel permits (`dial_permit` +
            // `accept_permit`), so release any extra pre-acquired `conn_permit`.
            drop(conn_permit);
            if pending.tx.send(stream).is_err() {
                debug!(rendezvous_id = *rendezvous_id, "dialer gone before accept");
            }
        }
        _ => {
            send_err(&mut stream, "malformed").await;
        }
    }
}

fn update_host_stats(stats: &RelayServerStats, hosts: &HashMap<String, HostEntry>) {
    let mut plain = 0u64;
    let mut tls = 0u64;
    for entry in hosts.values() {
        match entry.transport {
            RelayTransportKind::Plain => plain += 1,
            RelayTransportKind::Tls => tls += 1,
        }
    }
    stats.active_hosts.store(plain + tls, Ordering::Relaxed);
    stats.active_hosts_plain.store(plain, Ordering::Relaxed);
    stats.active_hosts_tls.store(tls, Ordering::Relaxed);
}

async fn handle_host_register(
    mut stream: RelayIo,
    device_id: String,
    transport: RelayTransportKind,
    state: Arc<RelayState>,
    mut shutdown: watch::Receiver<bool>,
) {
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::channel::<String>(64);
    let host_limit_hit = {
        let mut hosts = state.hosts.lock().expect("relay hosts");
        if !hosts.contains_key(&device_id) && hosts.len() >= state.cfg.max_hosts {
            true
        } else {
            hosts.insert(
                device_id.clone(),
                HostEntry {
                    conn_id,
                    transport,
                    tx,
                },
            );
            update_host_stats(&state.stats, &hosts);
            false
        }
    };
    if host_limit_hit {
        send_err(&mut stream, "host_limit").await;
        return;
    }

    if write_line_timeout(&mut stream, b"TRLY1 REGISTERED\n", RELAY_HANDSHAKE_TIMEOUT)
        .await
        .is_err()
    {
        remove_host_if_current(&state, &device_id, conn_id);
        return;
    }

    let ping_interval = state.cfg.ping_interval.max(Duration::from_millis(50));
    let mut ticker = tokio::time::interval(ping_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick so we wait a full interval before pinging.
    ticker.tick().await;
    let mut awaiting_pong = false;
    let mut read_buf = Vec::with_capacity(64);

    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            msg = rx.recv() => {
                match msg {
                    Some(line) => {
                        if write_line_timeout(&mut stream, line.as_bytes(), RELAY_HANDSHAKE_TIMEOUT).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = ticker.tick() => {
                if awaiting_pong {
                    debug!(%device_id, "relay host ping timeout");
                    break;
                }
                if write_line_timeout(&mut stream, b"TRLY1 PING\n", RELAY_HANDSHAKE_TIMEOUT).await.is_err() {
                    break;
                }
                awaiting_pong = true;
            }
            res = read_line_into_buf(&mut stream, &mut read_buf) => {
                match res {
                    Ok(line) if line == "TRLY1 PONG" => {
                        awaiting_pong = false;
                    }
                    Ok(_) => {
                        send_err(&mut stream, "malformed").await;
                        break;
                    }
                    Err(LineReadError::TooLong) => {
                        send_err(&mut stream, "line_too_long").await;
                        break;
                    }
                    Err(LineReadError::InvalidLine) => {
                        send_err(&mut stream, "malformed").await;
                        break;
                    }
                    Err(LineReadError::Eof | LineReadError::Io(_)) => break,
                }
            }
        }
    }

    remove_host_if_current(&state, &device_id, conn_id);
}

fn remove_host_if_current(state: &RelayState, device_id: &str, conn_id: u64) {
    let mut hosts = state.hosts.lock().expect("relay hosts");
    if hosts.get(device_id).is_some_and(|h| h.conn_id == conn_id) {
        hosts.remove(device_id);
        update_host_stats(&state.stats, &hosts);
    }
}

async fn handle_dial(
    mut client_stream: RelayIo,
    peer_addr: SocketAddr,
    transport: RelayTransportKind,
    target_device_id: String,
    channel: RelayChannel,
    state: Arc<RelayState>,
    mut shutdown: watch::Receiver<bool>,
) {
    let host_tx = {
        let hosts = state.hosts.lock().expect("relay hosts");
        hosts.get(&target_device_id).map(|h| h.tx.clone())
    };
    let Some(host_tx) = host_tx else {
        send_err(&mut client_stream, "host_offline").await;
        return;
    };

    let Ok(rendezvous_id) = generate_rendezvous_id() else {
        send_err(&mut client_stream, "internal").await;
        return;
    };

    let (tx, rx) = oneshot::channel::<RelayIo>();
    let limit_hit = {
        let mut pending = state.pending.lock().expect("relay pending");
        let host_pending = pending
            .values()
            .filter(|p| p.host_device_id == target_device_id)
            .count();
        if host_pending >= state.cfg.max_pending_per_host {
            true
        } else {
            pending.insert(
                rendezvous_id.clone(),
                PendingRendezvous {
                    host_device_id: target_device_id.clone(),
                    tx,
                },
            );
            false
        }
    };
    if limit_hit {
        send_err(&mut client_stream, "pending_limit").await;
        return;
    }
    let guard = PendingGuard {
        state: state.clone(),
        rendezvous_id: rendezvous_id.clone(),
    };

    let notify_line = format!("TRLY1 INCOMING {rendezvous_id} {}\n", channel.as_str());
    if host_tx.try_send(notify_line).is_err() {
        drop(guard);
        send_err(&mut client_stream, "host_offline").await;
        return;
    }

    let mut host_stream = tokio::select! {
        _ = wait_shutdown(&mut shutdown) => {
            drop(guard);
            return;
        }
        res = tokio::time::timeout(state.cfg.rendezvous_ttl, rx) => {
            drop(guard);
            match res {
                Ok(Ok(accepted)) => accepted,
                Ok(Err(_)) => {
                    send_err(&mut client_stream, "host_offline").await;
                    return;
                }
                Err(_) => {
                    send_err(&mut client_stream, "timeout").await;
                    return;
                }
            }
        }
    };

    let (res_c, res_h) = tokio::join!(
        write_line_timeout(&mut client_stream, b"TRLY1 OK\n", RELAY_HANDSHAKE_TIMEOUT),
        write_line_timeout(&mut host_stream, b"TRLY1 OK\n", RELAY_HANDSHAKE_TIMEOUT),
    );
    if res_c.is_err() || res_h.is_err() {
        debug!(%peer_addr, "relay OK write failed before bridge");
        return;
    }

    bridge_streams(
        client_stream,
        host_stream,
        peer_addr,
        transport,
        &state,
        shutdown,
    )
    .await;
}

struct TunnelGuard {
    stats: Arc<RelayServerStats>,
    transport: RelayTransportKind,
}

impl Drop for TunnelGuard {
    fn drop(&mut self) {
        self.stats.active_tunnels.fetch_sub(1, Ordering::Relaxed);
        match self.transport {
            RelayTransportKind::Plain => {
                self.stats
                    .active_tunnels_plain
                    .fetch_sub(1, Ordering::Relaxed);
            }
            RelayTransportKind::Tls => {
                self.stats
                    .active_tunnels_tls
                    .fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

async fn copy_half(
    mut reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    stats: &RelayServerStats,
    last_activity_ms: &AtomicU64,
    start: tokio::time::Instant,
) -> Result<(), ()> {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => {
                let res = tokio::time::timeout(RELAY_SHUTDOWN_TIMEOUT, async {
                    writer.flush().await?;
                    writer.shutdown().await
                })
                .await;
                return match res {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(_)) | Err(_) => Err(()),
                };
            }
            Ok(n) => {
                if writer.write_all(&buf[..n]).await.is_err() || writer.flush().await.is_err() {
                    return Err(());
                }
                stats.bytes_relayed.fetch_add(n as u64, Ordering::Relaxed);
                let elapsed = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
                last_activity_ms.store(elapsed, Ordering::Relaxed);
            }
            Err(_) => return Err(()),
        }
    }
}

async fn wait_idle_timeout(
    idle_timeout: Duration,
    last_activity_ms: &AtomicU64,
    start: tokio::time::Instant,
) {
    if idle_timeout.is_zero() {
        std::future::pending::<()>().await;
        return;
    }
    let timeout_ms = idle_timeout.as_millis().min(u64::MAX as u128) as u64;
    loop {
        let now_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let last_ms = last_activity_ms.load(Ordering::Relaxed);
        let idle_for = now_ms.saturating_sub(last_ms);
        if idle_for >= timeout_ms {
            return;
        }
        tokio::time::sleep(Duration::from_millis((timeout_ms - idle_for).max(1))).await;
    }
}

async fn bridge_streams(
    client_stream: RelayIo,
    host_stream: RelayIo,
    peer_addr: SocketAddr,
    transport: RelayTransportKind,
    state: &RelayState,
    mut shutdown: watch::Receiver<bool>,
) {
    state.stats.total_tunnels.fetch_add(1, Ordering::Relaxed);
    state.stats.active_tunnels.fetch_add(1, Ordering::Relaxed);
    match transport {
        RelayTransportKind::Plain => {
            state
                .stats
                .active_tunnels_plain
                .fetch_add(1, Ordering::Relaxed);
        }
        RelayTransportKind::Tls => {
            state
                .stats
                .active_tunnels_tls
                .fetch_add(1, Ordering::Relaxed);
        }
    }
    let _tunnel_guard = TunnelGuard {
        stats: state.stats.clone(),
        transport,
    };

    let start = tokio::time::Instant::now();
    let last_activity_ms = AtomicU64::new(0);
    let (cr, cw) = tokio::io::split(client_stream);
    let (hr, hw) = tokio::io::split(host_stream);

    let c2h = copy_half(cr, hw, &state.stats, &last_activity_ms, start);
    let h2c = copy_half(hr, cw, &state.stats, &last_activity_ms, start);
    tokio::pin!(c2h);
    tokio::pin!(h2c);

    let mut c2h_done = false;
    let mut h2c_done = false;
    while !(c2h_done && h2c_done) {
        tokio::select! {
            _ = wait_shutdown(&mut shutdown) => {
                debug!(%peer_addr, "relay tunnel cancelled on shutdown");
                break;
            }
            _ = wait_idle_timeout(state.cfg.idle_tunnel_timeout, &last_activity_ms, start) => {
                debug!(%peer_addr, "relay tunnel closed on idle timeout");
                break;
            }
            res = &mut c2h, if !c2h_done => {
                c2h_done = true;
                if res.is_err() {
                    debug!(%peer_addr, "relay tunnel c2h error; closing paired half");
                    break;
                }
            }
            res = &mut h2c, if !h2c_done => {
                h2c_done = true;
                if res.is_err() {
                    debug!(%peer_addr, "relay tunnel h2c error; closing paired half");
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn tls_test_server() -> (Arc<ServerConfig>, CertificateDer<'static>) {
        let mut params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
        let mut distinguished_name = DistinguishedName::new();
        distinguished_name.push(DnType::CommonName, "localhost");
        params.distinguished_name = distinguished_name;
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let cert_der = cert.der().clone();
        let server =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![cert_der.clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
                )
                .unwrap();
        (Arc::new(server), cert_der)
    }

    fn tls_test_client(root: CertificateDer<'static>) -> Arc<ClientConfig> {
        let mut roots = RootCertStore::empty();
        roots.add(root).unwrap();
        tls_client_config_with_roots(roots).unwrap()
    }

    async fn spawn_test_relay(
        cfg: RelayServerConfig,
    ) -> (SocketAddr, watch::Sender<bool>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = watch::channel(false);
        let handle = tokio::spawn(async move {
            let _ = run_relay_server(listener, cfg, rx).await;
        });
        (addr, tx, handle)
    }

    #[test]
    fn relay_channel_roundtrip() {
        for (ch, s) in [
            (RelayChannel::Control, "control"),
            (RelayChannel::File, "file"),
            (RelayChannel::Input, "input"),
            (RelayChannel::Screen, "screen"),
        ] {
            assert_eq!(ch.as_str(), s);
            assert_eq!(RelayChannel::parse(s), Some(ch));
        }
        assert_eq!(RelayChannel::parse("unknown"), None);
    }

    #[test]
    fn relay_endpoint_parser_keeps_legacy_and_tls_transports_explicit() {
        assert_eq!(
            RelayEndpoint::parse("relay.example.test").unwrap(),
            RelayEndpoint::Plain {
                address: "relay.example.test:45721".into()
            }
        );
        assert_eq!(
            RelayEndpoint::parse("relay.example.test:40000").unwrap(),
            RelayEndpoint::Plain {
                address: "relay.example.test:40000".into()
            }
        );
        assert_eq!(
            RelayEndpoint::parse("127.0.0.1").unwrap(),
            RelayEndpoint::Plain {
                address: "127.0.0.1:45721".into()
            }
        );
        assert_eq!(
            RelayEndpoint::parse("[2001:db8::1]").unwrap(),
            RelayEndpoint::Plain {
                address: "[2001:db8::1]:45721".into()
            }
        );
        assert_eq!(
            RelayEndpoint::parse("[2001:db8::1]:40000").unwrap(),
            RelayEndpoint::Plain {
                address: "[2001:db8::1]:40000".into()
            }
        );
        assert_eq!(
            RelayEndpoint::parse("relay+tls://relay.example.test").unwrap(),
            RelayEndpoint::Tls {
                address: "relay.example.test:45722".into(),
                server_name: "relay.example.test".into(),
            }
        );
        assert_eq!(
            RelayEndpoint::parse("relay+tls://[2001:db8::1]:443").unwrap(),
            RelayEndpoint::Tls {
                address: "[2001:db8::1]:443".into(),
                server_name: "2001:db8::1".into(),
            }
        );
    }

    #[test]
    fn relay_endpoint_parser_rejects_ambiguous_or_unsafe_authorities() {
        for value in [
            " relay.example.test",
            "relay.example.test ",
            "relay+tls://",
            "relay+tls://relay.example.test/path",
            "relay+tls://relay.example.test?x=1",
            "relay+tls://relay.example.test:0",
            "relay+tls://relay.example.test:not-a-port",
            "relay+tls://relay.example.test:1:2",
            "2001:db8::1",
            "relay://relay.example.test:45721",
            "https://relay.example.test:45721",
            "[2001:db8::1",
            "[]:45721",
            "relay.example.test:45721@evil.test",
        ] {
            assert!(
                RelayEndpoint::parse(value).is_err(),
                "endpoint should be rejected: {value}"
            );
        }
    }

    #[test]
    fn ct_eq_and_field_validation() {
        assert!(ct_eq(b"secret", b"secret"));
        assert!(!ct_eq(b"secret", b"Secret"));
        assert!(!ct_eq(b"secret", b"short"));
        assert!(is_valid_field("tdev_abc123"));
        assert!(is_valid_field("-"));
        assert!(!is_valid_field(""));
        assert!(!is_valid_field("has space"));
        assert!(!is_valid_field("has\nnewline"));
        assert!(!is_valid_field("has\rreturn"));
        assert!(!is_valid_field(&"a".repeat(129)));
    }

    #[tokio::test]
    async fn loopback_register_dial_accept_and_bridge_preserves_binary_bytes() {
        let cfg = RelayServerConfig {
            token: Some("top-secret-token".into()),
            ..Default::default()
        };
        let (addr, shutdown, handle) = spawn_test_relay(cfg).await;
        let addr_str = addr.to_string();

        let mut host = relay_register(
            &addr_str,
            "tdev_host",
            Some("top-secret-token"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .expect("host register");

        let addr_dial = addr_str.clone();
        let dial_task = tokio::spawn(async move {
            relay_dial(
                &addr_dial,
                "tdev_host",
                RelayChannel::Control,
                Some("top-secret-token"),
                RELAY_HANDSHAKE_TIMEOUT,
            )
            .await
        });

        let (rdv_id, ch) = host.next_incoming().await.expect("incoming");
        assert_eq!(ch, RelayChannel::Control);
        assert_eq!(rdv_id.len(), 32);

        let mut host_data = relay_accept(
            &addr_str,
            &rdv_id,
            Some("top-secret-token"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .expect("host accept");
        let (mut client_data, _) = dial_task.await.unwrap().expect("client dial");

        let payload_c2h = b"\x00\x01\x02HELLO_NOISE_BYTES\xff\xfe";
        let payload_h2c = b"\xaa\xbbREPLY_FROM_HOST\r\n\x00";
        client_data.write_all(payload_c2h).await.unwrap();
        let mut got_c2h = vec![0u8; payload_c2h.len()];
        host_data.read_exact(&mut got_c2h).await.unwrap();
        assert_eq!(got_c2h, payload_c2h);

        host_data.write_all(payload_h2c).await.unwrap();
        let mut got_h2c = vec![0u8; payload_h2c.len()];
        client_data.read_exact(&mut got_h2c).await.unwrap();
        assert_eq!(got_h2c, payload_h2c);

        let _ = shutdown.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn tls_relay_api_register_dial_accept_and_bridge_preserves_binary_bytes() {
        let plain_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_addr = tls_listener.local_addr().unwrap();
        let (server_config, root) = tls_test_server();
        let client_config = tls_test_client(root);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let server_task = tokio::spawn(run_relay_server_with_tls(
            plain_listener,
            Some((tls_listener, server_config)),
            RelayServerConfig {
                token: Some("api-tls-token".into()),
                ping_interval: Duration::from_secs(60),
                ..Default::default()
            },
            shutdown_rx,
            Arc::new(RelayServerStats::default()),
        ));
        let endpoint = format!("relay+tls://localhost:{}", tls_addr.port());

        let mut host = relay_register_with_tls_config(
            &endpoint,
            "api-tls-host",
            Some("api-tls-token"),
            RELAY_HANDSHAKE_TIMEOUT,
            client_config.clone(),
        )
        .await
        .unwrap();
        let dial_endpoint = endpoint.clone();
        let dial_config = client_config.clone();
        let dial_task = tokio::spawn(async move {
            relay_dial_with_tls_config(
                &dial_endpoint,
                "api-tls-host",
                RelayChannel::Control,
                Some("api-tls-token"),
                RELAY_HANDSHAKE_TIMEOUT,
                dial_config,
            )
            .await
        });

        let (rendezvous_id, channel) = host.next_incoming().await.unwrap();
        assert_eq!(channel, RelayChannel::Control);
        let mut accepted = relay_accept_with_tls_config(
            &endpoint,
            &rendezvous_id,
            Some("api-tls-token"),
            RELAY_HANDSHAKE_TIMEOUT,
            client_config,
        )
        .await
        .unwrap();
        let (mut dialed, _) = dial_task.await.unwrap().unwrap();

        let c2h = b"api-tls-dial\0\xff";
        dialed.write_all(c2h).await.unwrap();
        let mut got = vec![0u8; c2h.len()];
        accepted.read_exact(&mut got).await.unwrap();
        assert_eq!(got, c2h);
        let h2c = b"api-tls-host\xfe";
        accepted.write_all(h2c).await.unwrap();
        let mut got = vec![0u8; h2c.len()];
        dialed.read_exact(&mut got).await.unwrap();
        assert_eq!(got, h2c);

        drop(dialed);
        drop(accepted);
        drop(host);
        shutdown_tx.send(true).unwrap();
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn loopback_rejects_bad_token_and_offline_host() {
        let cfg = RelayServerConfig {
            token: Some("expected".into()),
            ..Default::default()
        };
        let (addr, shutdown, handle) = spawn_test_relay(cfg).await;
        let addr_str = addr.to_string();

        let err = relay_register(
            &addr_str,
            "tdev_host",
            Some("wrong"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .err()
        .expect("bad token should fail");
        assert!(err.to_string().contains("bad_token"));

        let err = relay_register(&addr_str, "tdev_host", None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .err()
            .expect("missing token should fail");
        assert!(err.to_string().contains("bad_token"));

        let err = relay_dial(
            &addr_str,
            "tdev_missing",
            RelayChannel::File,
            Some("expected"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .expect_err("offline host should fail");
        assert!(err.to_string().contains("host_offline"));

        let _ = shutdown.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn loopback_enforces_pending_limit_and_unknown_rendezvous_and_oversized_line() {
        let cfg = RelayServerConfig {
            token: None,
            max_pending_per_host: 1,
            rendezvous_ttl: Duration::from_secs(5),
            ping_interval: Duration::from_secs(60),
            ..Default::default()
        };
        let (addr, shutdown, handle) = spawn_test_relay(cfg).await;
        let addr_str = addr.to_string();

        let mut host = relay_register(&addr_str, "tdev_host", None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .unwrap();

        let addr1 = addr_str.clone();
        let d1 = tokio::spawn(async move {
            relay_dial(
                &addr1,
                "tdev_host",
                RelayChannel::Input,
                None,
                Duration::from_secs(5),
            )
            .await
        });

        let (rdv_id, ch) = host.next_incoming().await.unwrap();
        assert_eq!(ch, RelayChannel::Input);

        // Second dial while first is still pending must hit pending_limit.
        let err = relay_dial(
            &addr_str,
            "tdev_host",
            RelayChannel::Screen,
            None,
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .expect_err("second pending dial must fail");
        assert!(err.to_string().contains("pending_limit"));

        // Unknown rendezvous fails cleanly.
        let err = relay_accept(&addr_str, "deadbeef", None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .expect_err("unknown rendezvous must fail");
        assert!(err.to_string().contains("unknown_rendezvous"));

        // Oversized raw line (> 512 bytes) returns ERR line_too_long.
        let mut raw = TcpStream::connect(addr).await.unwrap();
        let huge = format!("TRLY1 REGISTER {} -\n", "x".repeat(600));
        raw.write_all(huge.as_bytes()).await.unwrap();
        let resp = read_line_bounded(&mut raw).await.unwrap();
        assert_eq!(resp, "TRLY1 ERR line_too_long");

        // Accept the first dial so task cleans up.
        let _h = relay_accept(&addr_str, &rdv_id, None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .unwrap();
        let _ = d1.await.unwrap().unwrap();

        let _ = shutdown.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn loopback_ping_pong_keeps_host_alive() {
        let cfg = RelayServerConfig {
            token: None,
            max_pending_per_host: 4,
            rendezvous_ttl: Duration::from_secs(5),
            ping_interval: Duration::from_millis(80),
            ..Default::default()
        };
        let (addr, shutdown, handle) = spawn_test_relay(cfg).await;
        let addr_str = addr.to_string();

        let mut host = relay_register(&addr_str, "tdev_ping", None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .unwrap();

        // Pump host.next_incoming while waiting > 2 ping intervals to ensure
        // PING/PONG exchanges succeed without disconnecting.
        let host_task = tokio::spawn(async move { host.next_incoming().await });
        tokio::time::sleep(Duration::from_millis(240)).await;

        let addr_dial = addr_str.clone();
        let dial_task = tokio::spawn(async move {
            relay_dial(
                &addr_dial,
                "tdev_ping",
                RelayChannel::Control,
                None,
                RELAY_HANDSHAKE_TIMEOUT,
            )
            .await
        });

        let (rdv, ch) = host_task.await.unwrap().expect("host survived pings");
        assert_eq!(ch, RelayChannel::Control);
        let _h = relay_accept(&addr_str, &rdv, None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .unwrap();
        let _c = dial_task.await.unwrap().unwrap();

        let _ = shutdown.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn host_blackhole_read_timeout() {
        assert_eq!(
            host_read_timeout_for_ping(Duration::from_secs(5)),
            Duration::from_secs(30)
        );
        assert_eq!(
            host_read_timeout_for_ping(Duration::from_secs(20)),
            Duration::from_secs(60)
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let line = read_line_bounded(&mut sock).await.unwrap();
            assert!(line.starts_with("TRLY1 REGISTER "));
            sock.write_all(b"TRLY1 REGISTERED\n").await.unwrap();
            sock.flush().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let mut host = relay_register(
            &addr.to_string(),
            "tdev_blackhole",
            None,
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap()
        .with_read_timeout(Duration::from_millis(80));
        assert_eq!(host.read_timeout(), Duration::from_millis(80));

        let started = std::time::Instant::now();
        let err = host
            .next_incoming()
            .await
            .expect_err("blackhole must time out");
        assert!(matches!(err, NetError::Timeout), "got {err:?}");
        assert!(started.elapsed() < Duration::from_secs(2));

        server_task.abort();
    }

    #[tokio::test]
    async fn enforces_max_hosts_and_max_connections() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = watch::channel(false);
        let stats = Arc::new(RelayServerStats::default());
        let cfg = RelayServerConfig {
            max_hosts: 1,
            max_connections: 2,
            ..Default::default()
        };
        let stats_srv = stats.clone();
        let handle = tokio::spawn(async move {
            let _ = run_relay_server_with_stats(listener, cfg, rx, stats_srv).await;
        });
        let addr_str = addr.to_string();

        let _host1 = relay_register(&addr_str, "tdev_h1", None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(stats.active_hosts.load(Ordering::Relaxed), 1);

        let err = relay_register(&addr_str, "tdev_h2", None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .err()
            .expect("max_hosts should reject second host");
        assert!(err.to_string().contains("host_limit"), "err: {err}");
        assert_eq!(stats.active_hosts.load(Ordering::Relaxed), 1);

        let idle_conn = TcpStream::connect(addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let mut third_conn = TcpStream::connect(addr).await.unwrap();
        let res = tokio::time::timeout(Duration::from_secs(1), read_line_bounded(&mut third_conn))
            .await
            .expect("excess connection must be dropped promptly");
        assert!(matches!(
            res,
            Err(LineReadError::Eof | LineReadError::Io(_))
        ));

        drop(idle_conn);
        let _ = tx.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn stats_track_hosts_tunnels_bytes_and_auth_rejections() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = watch::channel(false);
        let stats = Arc::new(RelayServerStats::default());
        let cfg = RelayServerConfig {
            token: Some("secret-tok".into()),
            ..Default::default()
        };
        let stats_srv = stats.clone();
        let handle = tokio::spawn(async move {
            let _ = run_relay_server_with_stats(listener, cfg, rx, stats_srv).await;
        });
        let addr_str = addr.to_string();

        let _ = relay_register(
            &addr_str,
            "tdev_bad",
            Some("wrong"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(stats.auth_rejections.load(Ordering::Relaxed), 1);

        let mut host = relay_register(
            &addr_str,
            "tdev_stats",
            Some("secret-tok"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(stats.active_hosts.load(Ordering::Relaxed), 1);

        let dial_addr = addr_str.clone();
        let dial = tokio::spawn(async move {
            relay_dial(
                &dial_addr,
                "tdev_stats",
                RelayChannel::Control,
                Some("secret-tok"),
                RELAY_HANDSHAKE_TIMEOUT,
            )
            .await
        });
        let (rdv, _) = host.next_incoming().await.unwrap();
        let mut h_stream =
            relay_accept(&addr_str, &rdv, Some("secret-tok"), RELAY_HANDSHAKE_TIMEOUT)
                .await
                .unwrap();
        let (mut c_stream, _) = dial.await.unwrap().unwrap();

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(stats.active_tunnels.load(Ordering::Relaxed), 1);
        assert_eq!(stats.total_tunnels.load(Ordering::Relaxed), 1);

        c_stream.write_all(b"0123456789").await.unwrap();
        let mut buf = [0u8; 10];
        h_stream.read_exact(&mut buf).await.unwrap();
        h_stream.write_all(b"abcdefg").await.unwrap();
        let mut buf2 = [0u8; 7];
        c_stream.read_exact(&mut buf2).await.unwrap();
        assert_eq!(stats.bytes_relayed.load(Ordering::Relaxed), 17);

        drop(c_stream);
        drop(h_stream);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(stats.active_tunnels.load(Ordering::Relaxed), 0);
        assert_eq!(stats.total_tunnels.load(Ordering::Relaxed), 1);

        drop(host);
        let _ = tx.send(true);
        let _ = handle.await;
        assert_eq!(stats.active_hosts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn shutdown_drains_active_bridged_tunnels() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = watch::channel(false);
        let stats = Arc::new(RelayServerStats::default());
        let stats_srv = stats.clone();
        let handle = tokio::spawn(async move {
            let _ =
                run_relay_server_with_stats(listener, RelayServerConfig::default(), rx, stats_srv)
                    .await;
        });
        let addr_str = addr.to_string();

        let mut host = relay_register(&addr_str, "tdev_drain", None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .unwrap();
        let dial_addr = addr_str.clone();
        let dial = tokio::spawn(async move {
            relay_dial(
                &dial_addr,
                "tdev_drain",
                RelayChannel::Screen,
                None,
                RELAY_HANDSHAKE_TIMEOUT,
            )
            .await
        });
        let (rdv, _) = host.next_incoming().await.unwrap();
        let mut h_stream = relay_accept(&addr_str, &rdv, None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .unwrap();
        let (mut c_stream, _) = dial.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(stats.active_tunnels.load(Ordering::Relaxed), 1);

        let _ = tx.send(true);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("relay shutdown must drain within 2s")
            .unwrap();
        assert_eq!(stats.active_tunnels.load(Ordering::Relaxed), 0);
        assert_eq!(stats.active_hosts.load(Ordering::Relaxed), 0);

        let mut tmp = [0u8; 1];
        assert!(matches!(c_stream.read(&mut tmp).await, Ok(0) | Err(_)));
        assert!(matches!(h_stream.read(&mut tmp).await, Ok(0) | Err(_)));
    }

    #[tokio::test]
    async fn read_line_into_buf_preserves_partial_bytes_across_select_cancellation() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        let mut buf = Vec::new();

        writer.write_all(b"TRLY1 PO").await.unwrap();
        let cancelled = tokio::select! {
            _ = read_line_into_buf(&mut reader, &mut buf) => false,
            _ = tokio::time::sleep(Duration::from_millis(20)) => true,
        };
        assert!(cancelled, "incomplete line should wait and get cancelled");
        assert_eq!(buf, b"TRLY1 PO");

        writer.write_all(b"NG\nTRLY1 PING\n").await.unwrap();
        let line1 = read_line_into_buf(&mut reader, &mut buf).await.unwrap();
        assert_eq!(line1, "TRLY1 PONG");
        assert!(buf.is_empty(), "must not consume past newline: {buf:?}");

        let line2 = read_line_into_buf(&mut reader, &mut buf).await.unwrap();
        assert_eq!(line2, "TRLY1 PING");

        // Exact max-length line (511 ASCII bytes + '\n' = 512 bytes) succeeds.
        let exact_max = format!("{}\n", "a".repeat(RELAY_MAX_LINE_BYTES - 1));
        writer.write_all(exact_max.as_bytes()).await.unwrap();
        let got_max = read_line_into_buf(&mut reader, &mut buf).await.unwrap();
        assert_eq!(got_max.len(), RELAY_MAX_LINE_BYTES - 1);

        // 512 bytes without '\n' triggers TooLong.
        let too_long = "b".repeat(RELAY_MAX_LINE_BYTES);
        writer.write_all(too_long.as_bytes()).await.unwrap();
        assert!(matches!(
            read_line_into_buf(&mut reader, &mut buf).await,
            Err(LineReadError::TooLong)
        ));
    }

    #[tokio::test]
    async fn host_register_preserves_partial_pong_across_incoming_dispatch() {
        let cfg = RelayServerConfig {
            ping_interval: Duration::from_secs(60),
            ..Default::default()
        };
        let (addr, shutdown, handle) = spawn_test_relay(cfg).await;
        let addr_str = addr.to_string();

        let mut host = TcpStream::connect(addr).await.unwrap();
        host.write_all(b"TRLY1 REGISTER tdev_split -\n")
            .await
            .unwrap();
        assert_eq!(
            read_line_bounded(&mut host).await.unwrap(),
            "TRLY1 REGISTERED"
        );

        // Send partial PONG before triggering an INCOMING rendezvous in select!.
        host.write_all(b"TRLY1 PO").await.unwrap();
        host.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        let dial_addr = addr_str.clone();
        let dial_task = tokio::spawn(async move {
            relay_dial(
                &dial_addr,
                "tdev_split",
                RelayChannel::Control,
                None,
                RELAY_HANDSHAKE_TIMEOUT,
            )
            .await
        });

        let incoming = read_line_bounded(&mut host).await.unwrap();
        let rdv = incoming
            .strip_prefix("TRLY1 INCOMING ")
            .and_then(|rest| rest.strip_suffix(" control"))
            .expect("incoming control line")
            .to_string();

        // Now complete the partial PONG; framing must remain intact.
        host.write_all(b"NG\n").await.unwrap();
        host.flush().await.unwrap();

        let _accepted = relay_accept(&addr_str, &rdv, None, RELAY_HANDSHAKE_TIMEOUT)
            .await
            .unwrap();
        let _dialed = dial_task.await.unwrap().unwrap();

        let _ = shutdown.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn saturated_semaphore_drops_excess_connections_promptly_and_bounds_send_err_shutdown() {
        let plain_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plain_addr = plain_listener.local_addr().unwrap();
        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_addr = tls_listener.local_addr().unwrap();
        let (server_config, _root) = tls_test_server();
        let (tx, rx) = watch::channel(false);
        let stats = Arc::new(RelayServerStats::default());
        let cfg = RelayServerConfig {
            max_connections: 1,
            ping_interval: Duration::from_secs(60),
            ..Default::default()
        };
        let handle = tokio::spawn(run_relay_server_with_tls(
            plain_listener,
            Some((tls_listener, server_config)),
            cfg,
            rx,
            stats,
        ));

        // Hold the sole semaphore permit with an active registered host.
        let mut holder = TcpStream::connect(plain_addr).await.unwrap();
        holder
            .write_all(b"TRLY1 REGISTER tdev_holder -\n")
            .await
            .unwrap();
        assert_eq!(
            read_line_bounded(&mut holder).await.unwrap(),
            "TRLY1 REGISTERED"
        );

        // Excess plaintext and TLS-port connections must be dropped promptly.
        let mut excess_plain = TcpStream::connect(plain_addr).await.unwrap();
        let plain_res =
            tokio::time::timeout(Duration::from_secs(1), read_line_bounded(&mut excess_plain))
                .await
                .expect("excess plaintext connection must be dropped promptly");
        assert!(matches!(
            plain_res,
            Err(LineReadError::Eof | LineReadError::Io(_))
        ));

        let mut excess_tls = TcpStream::connect(tls_addr).await.unwrap();
        let mut byte = [0u8; 1];
        let tls_res = tokio::time::timeout(Duration::from_secs(1), excess_tls.read(&mut byte))
            .await
            .expect("excess TLS connection must be dropped promptly");
        assert!(matches!(tls_res, Ok(0) | Err(_)));

        // Releasing the permit restores capacity for a subsequent host.
        drop(holder);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut recovered = None;
        while tokio::time::Instant::now() < deadline {
            if let Ok(ctrl) = relay_register(
                &plain_addr.to_string(),
                "tdev_recovered",
                None,
                Duration::from_millis(250),
            )
            .await
            {
                recovered = Some(ctrl);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            recovered.is_some(),
            "capacity must recover once permit is dropped"
        );

        // Verify send_err shutdown timeout bounds slowloris shutdown stalls.
        struct SlowShutdownStream {
            written: Vec<u8>,
        }
        impl AsyncRead for SlowShutdownStream {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        impl AsyncWrite for SlowShutdownStream {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<std::io::Result<usize>> {
                self.written.extend_from_slice(buf);
                Poll::Ready(Ok(buf.len()))
            }
            fn poll_flush(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Pending
            }
        }

        let mut slow: RelayIo = Box::new(SlowShutdownStream {
            written: Vec::new(),
        });
        let started = std::time::Instant::now();
        tokio::time::timeout(
            RELAY_SHUTDOWN_TIMEOUT + Duration::from_secs(2),
            send_err(&mut slow, "malformed"),
        )
        .await
        .expect("send_err must bound slow shutdown");
        assert!(started.elapsed() < RELAY_SHUTDOWN_TIMEOUT + Duration::from_secs(2));

        drop(recovered);
        let _ = tx.send(true);
        let _ = handle.await.unwrap();
    }

    #[tokio::test]
    async fn bridge_streams_flushes_writes_and_cancels_paired_half_on_error() {
        struct BufferedFlushStream {
            pending: Vec<u8>,
            flushed_tx: mpsc::UnboundedSender<Vec<u8>>,
        }
        impl AsyncRead for BufferedFlushStream {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Pending
            }
        }
        impl AsyncWrite for BufferedFlushStream {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<std::io::Result<usize>> {
                self.pending.extend_from_slice(buf);
                Poll::Ready(Ok(buf.len()))
            }
            fn poll_flush(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                if !self.pending.is_empty() {
                    let batch = std::mem::take(&mut self.pending);
                    let _ = self.flushed_tx.send(batch);
                }
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        struct FailingReadStream;
        impl AsyncRead for FailingReadStream {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "simulated read error",
                )))
            }
        }
        impl AsyncWrite for FailingReadStream {
            fn poll_write(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<std::io::Result<usize>> {
                Poll::Ready(Ok(buf.len()))
            }
            fn poll_flush(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        // Verify copy_half flushes writes promptly even before EOF.
        let (mut src_writer, src_reader) = tokio::io::duplex(256);
        let (flushed_tx, mut flushed_rx) = mpsc::unbounded_channel();
        let sink = BufferedFlushStream {
            pending: Vec::new(),
            flushed_tx,
        };
        let stats = Arc::new(RelayServerStats::default());
        let last_activity_ms = Arc::new(AtomicU64::new(0));
        let start = tokio::time::Instant::now();
        let copy_stats = stats.clone();
        let copy_activity = last_activity_ms.clone();
        let copy_task = tokio::spawn(async move {
            copy_half(src_reader, sink, &copy_stats, &copy_activity, start).await
        });
        src_writer.write_all(b"flush-me").await.unwrap();
        let flushed = tokio::time::timeout(Duration::from_secs(1), flushed_rx.recv())
            .await
            .expect("copy_half must flush without waiting for EOF")
            .expect("flushed chunk");
        assert_eq!(flushed, b"flush-me");
        drop(src_writer);
        assert!(copy_task.await.unwrap().is_ok());

        // Verify error in one bridge direction cancels and closes the paired half cleanly.
        let (mut peer_end, host_bridge_end) = tokio::io::duplex(256);
        let state = RelayState {
            cfg: RelayServerConfig {
                idle_tunnel_timeout: Duration::from_secs(60),
                ..Default::default()
            },
            stats: Arc::new(RelayServerStats::default()),
            conn_semaphore: Arc::new(Semaphore::new(4)),
            preauth_semaphore: Arc::new(Semaphore::new(2)),
            accept_preauth_semaphore: Arc::new(Semaphore::new(4)),
            next_conn_id: AtomicU64::new(1),
            hosts: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
        };
        let (_tx, rx) = watch::channel(false);
        let bridge_addr = SocketAddr::from(([127, 0, 0, 1], 1));
        tokio::time::timeout(
            Duration::from_secs(1),
            bridge_streams(
                Box::new(FailingReadStream),
                Box::new(host_bridge_end),
                bridge_addr,
                RelayTransportKind::Plain,
                &state,
                rx,
            ),
        )
        .await
        .expect("error in one half must cancel paired half immediately");
        let mut buf = [0u8; 1];
        assert_eq!(peer_end.read(&mut buf).await.unwrap(), 0);
        assert_eq!(state.stats.active_tunnels.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn low_latency_configuration_sets_tcp_nodelay_for_plain_and_tls() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (plain_client, plain_server) =
            tokio::join!(TcpStream::connect(addr), listener.accept());
        let plain_client = plain_client.unwrap();
        let (plain_server, _) = plain_server.unwrap();
        plain_client.set_nodelay(false).unwrap();
        plain_server.set_nodelay(false).unwrap();
        configure_accepted_relay_tcp(&plain_server);
        assert!(plain_server.nodelay().unwrap());

        let plain_relay = RelayStream::Plain(plain_client);
        plain_relay.configure_low_latency();
        let RelayStream::Plain(ref inner_plain) = plain_relay else {
            unreachable!();
        };
        assert!(inner_plain.nodelay().unwrap());

        // Verify TLS accepted socket & RelayStream::Tls::configure_low_latency.
        let (server_config, root) = tls_test_server();
        let client_config = tls_test_client(root);
        let acceptor = TlsAcceptor::from(server_config);
        let connector = TlsConnector::from(client_config);

        let accept_task = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            sock.set_nodelay(false).unwrap();
            configure_accepted_relay_tcp(&sock);
            let tls = acceptor.accept(sock).await.unwrap();
            assert!(tls.get_ref().0.nodelay().unwrap());
            tls
        });

        let client_sock = TcpStream::connect(addr).await.unwrap();
        client_sock.set_nodelay(false).unwrap();
        let server_name = ServerName::try_from("localhost".to_string()).unwrap();
        let client_tls = connector.connect(server_name, client_sock).await.unwrap();
        assert!(!client_tls.get_ref().0.nodelay().unwrap());
        let tls_relay = RelayStream::Tls(Box::new(client_tls));
        tls_relay.configure_low_latency();
        let RelayStream::Tls(ref inner_tls) = tls_relay else {
            unreachable!();
        };
        assert!(inner_tls.get_ref().0.nodelay().unwrap());

        let _server_tls = accept_task.await.unwrap();
    }

    #[tokio::test]
    async fn stats_split_plain_and_tls_and_track_handshake_and_limit_drops() {
        let plain_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plain_addr = plain_listener.local_addr().unwrap();
        let tls_addr = tls_listener.local_addr().unwrap();
        let (server_cfg, root_cert) = tls_test_server();
        let client_tls_cfg = tls_test_client(root_cert);

        let (tx, rx) = watch::channel(false);
        let stats = Arc::new(RelayServerStats::default());
        let cfg = RelayServerConfig {
            max_connections: 3,
            ..Default::default()
        };
        let stats_srv = stats.clone();
        let srv = tokio::spawn(async move {
            let _ = run_relay_server_with_tls(
                plain_listener,
                Some((tls_listener, server_cfg)),
                cfg,
                rx,
                stats_srv,
            )
            .await;
        });

        // 1. Plain host + plain tunnel updates plain counters without touching TLS counters.
        let mut plain_host = relay_register(
            &plain_addr.to_string(),
            "tdev_plain_h",
            None,
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(stats.active_hosts.load(Ordering::Relaxed), 1);
        assert_eq!(stats.active_hosts_plain.load(Ordering::Relaxed), 1);
        assert_eq!(stats.active_hosts_tls.load(Ordering::Relaxed), 0);

        let p_addr = plain_addr.to_string();
        let p_dial = tokio::spawn(async move {
            relay_dial(
                &p_addr,
                "tdev_plain_h",
                RelayChannel::Control,
                None,
                RELAY_HANDSHAKE_TIMEOUT,
            )
            .await
        });
        let (rdv_p, _) = plain_host.next_incoming().await.unwrap();
        let p_h = relay_accept(
            &plain_addr.to_string(),
            &rdv_p,
            None,
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap();
        let (p_c, _) = p_dial.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(stats.active_tunnels_plain.load(Ordering::Relaxed), 1);
        assert_eq!(stats.active_tunnels_tls.load(Ordering::Relaxed), 0);

        // With 3 permits occupied (plain_host + p_h + p_c), a 4th connection triggers conn_limit_drops.
        let _excess = TcpStream::connect(plain_addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(stats.conn_limit_drops.load(Ordering::Relaxed) >= 1);

        drop(p_h);
        drop(p_c);
        drop(plain_host);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(stats.active_hosts_plain.load(Ordering::Relaxed), 0);
        assert_eq!(stats.active_tunnels_plain.load(Ordering::Relaxed), 0);

        // 2. Non-TLS garbage on TLS port triggers tls_handshake_failures.
        let mut garbage = TcpStream::connect(tls_addr).await.unwrap();
        garbage.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        drop(garbage);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(stats.tls_handshake_failures.load(Ordering::Relaxed), 1);

        // 3. Valid TLS host + TLS tunnel tracks active_hosts_tls & active_tunnels_tls.
        let tls_endpoint = format!("relay+tls://localhost:{}", tls_addr.port());
        let mut tls_host = relay_register_with_tls_config(
            &tls_endpoint,
            "tdev_tls_h",
            None,
            RELAY_HANDSHAKE_TIMEOUT,
            client_tls_cfg.clone(),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(stats.active_hosts_tls.load(Ordering::Relaxed), 1);
        assert_eq!(stats.active_hosts_plain.load(Ordering::Relaxed), 0);

        let ep_dial = tls_endpoint.clone();
        let cfg_dial = client_tls_cfg.clone();
        let t_dial = tokio::spawn(async move {
            relay_dial_with_tls_config(
                &ep_dial,
                "tdev_tls_h",
                RelayChannel::Screen,
                None,
                RELAY_HANDSHAKE_TIMEOUT,
                cfg_dial,
            )
            .await
        });
        let (rdv_t, _) = tls_host.next_incoming().await.unwrap();
        let t_h = relay_accept_with_tls_config(
            &tls_endpoint,
            &rdv_t,
            None,
            RELAY_HANDSHAKE_TIMEOUT,
            client_tls_cfg,
        )
        .await
        .unwrap();
        let (t_c, _) = t_dial.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(stats.active_tunnels_tls.load(Ordering::Relaxed), 1);
        assert_eq!(stats.active_tunnels_plain.load(Ordering::Relaxed), 0);

        drop(t_h);
        drop(t_c);
        drop(tls_host);
        let _ = tx.send(true);
        let _ = srv.await;
    }

    #[test]
    fn relay_failure_category_classifier_covers_tls_auth_limits_and_timeout() {
        assert_eq!(
            classify_relay_error(&NetError::Timeout),
            RelayFailureCategory::Timeout
        );
        assert_eq!(
            classify_relay_error_msg(
                "relay TLS handshake failed: invalid peer certificate: UnknownIssuer"
            ),
            RelayFailureCategory::TlsCertificate
        );
        assert_eq!(
            classify_relay_error_msg("relay TLS handshake timed out"),
            RelayFailureCategory::TlsTimeout
        );
        assert_eq!(
            classify_relay_error_msg("relay TLS handshake failed: unexpected EOF"),
            RelayFailureCategory::TlsHandshake
        );
        assert_eq!(
            classify_relay_error_msg("relay error: bad_token"),
            RelayFailureCategory::AuthRejected
        );
        assert_eq!(
            classify_relay_error_msg("relay error: host_offline"),
            RelayFailureCategory::HostOffline
        );
        assert_eq!(
            classify_relay_error_msg("relay error: host_limit"),
            RelayFailureCategory::HostLimit
        );
        assert_eq!(
            classify_relay_error_msg("relay error: pending_limit"),
            RelayFailureCategory::PendingLimit
        );
        assert_eq!(
            classify_relay_error_msg("relay: malformed server control line"),
            RelayFailureCategory::Protocol
        );
        assert_eq!(
            endpoint_transport_mode("relay+tls://relay.example.test:45722"),
            Some("tls")
        );
        assert_eq!(
            endpoint_transport_mode("relay.example.test:45721"),
            Some("plain")
        );
        assert_eq!(
            endpoint_transport_mode("tls://relay.example.test:45722"),
            None
        );
    }

    #[test]
    fn default_tls_client_config_is_cached_across_calls() {
        let a = default_tls_client_config().unwrap();
        let b = default_tls_client_config().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[tokio::test]
    async fn tight_max_connections_rendezvous_does_not_self_deadlock() {
        // Exact capacity for 1 registered host + 1 bridged tunnel (2 sockets) = 3.
        // Previously, 2 dialers or a single dialer + slowloris starved TRLY1 ACCEPT
        // until rendezvous_ttl expired.
        let cfg = RelayServerConfig {
            token: Some("tight-tok".into()),
            max_connections: 3,
            rendezvous_ttl: Duration::from_secs(3),
            ping_interval: Duration::from_secs(60),
            ..Default::default()
        };
        let (addr, shutdown, handle) = spawn_test_relay(cfg).await;
        let addr_str = addr.to_string();

        let mut host = relay_register(
            &addr_str,
            "tdev_tight",
            Some("tight-tok"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap();

        // Dial 1 occupies dial_permit + pre-reserved accept_permit (all 3 permits in use).
        let addr_d1 = addr_str.clone();
        let dial1 = tokio::spawn(async move {
            relay_dial(
                &addr_d1,
                "tdev_tight",
                RelayChannel::Control,
                Some("tight-tok"),
                Duration::from_secs(2),
            )
            .await
        });

        let (rdv1, ch1) = tokio::time::timeout(Duration::from_secs(2), host.next_incoming())
            .await
            .expect("host must receive INCOMING promptly")
            .unwrap();
        assert_eq!(ch1, RelayChannel::Control);

        // While dial1 is pending (holding all 3 permits), a second DIAL must be
        // rejected with server_busy (WouldBlock) instead of blocking ACCEPT.
        let dial2_err = relay_dial(
            &addr_str,
            "tdev_tight",
            RelayChannel::Control,
            Some("tight-tok"),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                dial2_err,
                NetError::Io(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::UnexpectedEof
            ),
            "second dial under tight limit must fail fast, got {dial2_err:?}"
        );

        // Host ACCEPT for dial1 MUST succeed even with 0 free conn_semaphore permits!
        let mut h_stream = tokio::time::timeout(
            Duration::from_secs(2),
            relay_accept(&addr_str, &rdv1, Some("tight-tok"), Duration::from_secs(2)),
        )
        .await
        .expect("relay_accept must not self-deadlock under tight max_connections")
        .unwrap();
        let (mut c_stream, _) = dial1.await.unwrap().unwrap();

        c_stream.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        h_stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        drop(c_stream);
        drop(h_stream);
        drop(host);
        let _ = shutdown.send(true);
        let _ = handle.await;
    }

    #[tokio::test]
    async fn preauth_slowloris_cannot_starve_rendezvous_accept() {
        // Capacity for 1 host + 2 slowloris (preauth capped at max_conns/2 = 3) + 1 tunnel = 6.
        let cfg = RelayServerConfig {
            token: Some("sl-tok".into()),
            max_connections: 6,
            rendezvous_ttl: Duration::from_secs(3),
            ping_interval: Duration::from_secs(60),
            ..Default::default()
        };
        let (addr, shutdown, handle) = spawn_test_relay(cfg).await;
        let addr_str = addr.to_string();

        let mut host = relay_register(
            &addr_str,
            "tdev_sl",
            Some("sl-tok"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap();

        // Open 5 silent slowloris sockets; preauth cap (3) must drop the excess so
        // conn_semaphore keeps headroom for authenticated DIAL + ACCEPT!
        let mut slowloris = Vec::new();
        for _ in 0..5 {
            slowloris.push(TcpStream::connect(addr).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Close 1 slowloris slot or verify preauth headroom still admits DIAL + ACCEPT
        // once a preauth slot is free (and even while 2 slowloris remain held).
        slowloris.truncate(2);
        tokio::time::sleep(Duration::from_millis(40)).await;

        let addr_d = addr_str.clone();
        let dial = tokio::spawn(async move {
            relay_dial(
                &addr_d,
                "tdev_sl",
                RelayChannel::File,
                Some("sl-tok"),
                Duration::from_secs(2),
            )
            .await
        });
        let (rdv, ch) = tokio::time::timeout(Duration::from_secs(2), host.next_incoming())
            .await
            .expect("host must receive INCOMING despite slowloris sockets")
            .unwrap();
        assert_eq!(ch, RelayChannel::File);
        let mut h_stream = relay_accept(&addr_str, &rdv, Some("sl-tok"), Duration::from_secs(2))
            .await
            .unwrap();
        let (mut c_stream, _) = dial.await.unwrap().unwrap();
        c_stream.write_all(b"ok").await.unwrap();
        let mut buf = [0u8; 2];
        h_stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ok");

        drop(slowloris);
        drop(c_stream);
        drop(h_stream);
        drop(host);
        let _ = shutdown.send(true);
        let _ = handle.await;
    }
}
