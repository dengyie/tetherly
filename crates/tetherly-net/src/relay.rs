// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Self-hosted E2E blind TCP relay (`TRLY1` rendezvous protocol).
//!
//! Peers authenticate to each other end-to-end with Noise inside the relayed
//! TCP stream; the relay itself only parses bounded ASCII control lines to
//! pair a waiting host with an incoming dialer and then bridges raw bytes.

#![forbid(unsafe_code)]

use crate::error::NetError;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, warn};

pub const DEFAULT_RELAY_PORT: u16 = 45721;
pub const RELAY_MAX_LINE_BYTES: usize = 512;
pub const RELAY_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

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
    pub rendezvous_ttl: Duration,
    pub ping_interval: Duration,
}

impl Default for RelayServerConfig {
    fn default() -> Self {
        Self {
            token: None,
            max_pending_per_host: 32,
            rendezvous_ttl: Duration::from_secs(15),
            ping_interval: Duration::from_secs(20),
        }
    }
}

/// Host control channel connected to a relay server.
pub struct RelayHostControl {
    stream: TcpStream,
}

impl RelayHostControl {
    /// Wait for the next incoming rendezvous from the relay, transparently
    /// answering server `TRLY1 PING` heartbeats with `TRLY1 PONG`.
    pub async fn next_incoming(&mut self) -> Result<(String, RelayChannel), NetError> {
        loop {
            let line = read_line_bounded(&mut self.stream)
                .await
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
        "pending_limit" => std::io::ErrorKind::WouldBlock,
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
/// without consuming any bytes beyond `\n` from `stream`.
async fn read_line_bounded(stream: &mut TcpStream) -> Result<String, LineReadError> {
    let mut line = Vec::with_capacity(64);
    let mut peek_buf = [0u8; RELAY_MAX_LINE_BYTES];

    loop {
        let n = stream
            .peek(&mut peek_buf)
            .await
            .map_err(LineReadError::Io)?;
        if n == 0 {
            return Err(LineReadError::Eof);
        }
        if let Some(pos) = peek_buf[..n].iter().position(|&b| b == b'\n') {
            let consume = pos + 1;
            if line.len() + consume > RELAY_MAX_LINE_BYTES {
                return Err(LineReadError::TooLong);
            }
            let mut exact = vec![0u8; consume];
            stream
                .read_exact(&mut exact)
                .await
                .map_err(LineReadError::Io)?;
            line.extend_from_slice(&exact);
            break;
        }
        if line.len() + n >= RELAY_MAX_LINE_BYTES {
            return Err(LineReadError::TooLong);
        }
        let mut exact = vec![0u8; n];
        stream
            .read_exact(&mut exact)
            .await
            .map_err(LineReadError::Io)?;
        line.extend_from_slice(&exact);
    }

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

async fn write_line_timeout(
    stream: &mut TcpStream,
    bytes: &[u8],
    timeout: Duration,
) -> Result<(), NetError> {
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
    let id = tetherly_crypto::Identity::generate()?;
    let raw = id.to_bytes();
    let mut out = String::with_capacity(32);
    for b in &raw[..16] {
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

async fn connect_relay(relay_addr: &str) -> Result<(TcpStream, SocketAddr), NetError> {
    let normalized = normalize_relay_addr(relay_addr)?;
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host(&normalized).await?.collect();
    if addrs.is_empty() {
        return Err(NetError::Io(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "relay address resolved to no sockets",
        )));
    }
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect(addr).await {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok((stream, addr));
            }
            Err(e) => last_err = Some(e),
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
) -> Result<(TcpStream, SocketAddr), NetError> {
    if !is_valid_field(target_device_id) {
        return Err(io_invalid_input("relay: invalid target_device_id"));
    }
    let tok = format_token_field(token)?.to_string();
    let target = target_device_id.to_string();

    tokio::time::timeout(timeout, async move {
        let (mut stream, peer_addr) = connect_relay(relay_addr).await?;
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
    if !is_valid_field(device_id) {
        return Err(io_invalid_input("relay: invalid device_id"));
    }
    let tok = format_token_field(token)?.to_string();
    let dev = device_id.to_string();

    tokio::time::timeout(timeout, async move {
        let (mut stream, _) = connect_relay(relay_addr).await?;
        let req = format!("TRLY1 REGISTER {dev} {tok}\n");
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;
        let resp = read_line_bounded(&mut stream)
            .await
            .map_err(line_err_to_net)?;
        if resp == "TRLY1 REGISTERED" {
            return Ok(RelayHostControl { stream });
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
) -> Result<TcpStream, NetError> {
    if !is_valid_field(rendezvous_id) {
        return Err(io_invalid_input("relay: invalid rendezvous_id"));
    }
    let tok = format_token_field(token)?.to_string();
    let rdv = rendezvous_id.to_string();

    tokio::time::timeout(timeout, async move {
        let (mut stream, _) = connect_relay(relay_addr).await?;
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

struct HostEntry {
    conn_id: u64,
    tx: mpsc::Sender<String>,
}

struct PendingRendezvous {
    host_device_id: String,
    tx: oneshot::Sender<TcpStream>,
}

struct RelayState {
    cfg: RelayServerConfig,
    next_conn_id: AtomicU64,
    hosts: Mutex<HashMap<String, HostEntry>>,
    pending: Mutex<HashMap<String, PendingRendezvous>>,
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
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), NetError> {
    let state = Arc::new(RelayState {
        cfg,
        next_conn_id: AtomicU64::new(1),
        hosts: Mutex::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
    });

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
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer_addr)) => {
                        let _ = stream.set_nodelay(true);
                        let state = state.clone();
                        let stop = shutdown.clone();
                        tokio::spawn(async move {
                            handle_client(stream, peer_addr, state, stop).await;
                        });
                    }
                    Err(e) => {
                        warn!(%e, "relay accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }
    Ok(())
}

async fn send_err(stream: &mut TcpStream, reason: &str) {
    let line = format!("TRLY1 ERR {reason}\n");
    let _ = write_line_timeout(stream, line.as_bytes(), RELAY_HANDSHAKE_TIMEOUT).await;
    let _ = stream.shutdown().await;
}

async fn handle_client(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<RelayState>,
    shutdown: watch::Receiver<bool>,
) {
    let line =
        match tokio::time::timeout(RELAY_HANDSHAKE_TIMEOUT, read_line_bounded(&mut stream)).await {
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
        };

    let parts: Vec<&str> = line.split(' ').collect();
    match parts.as_slice() {
        ["TRLY1", "REGISTER", device_id, token_or_dash] => {
            if !is_valid_field(device_id) || !is_valid_field(token_or_dash) {
                send_err(&mut stream, "malformed").await;
                return;
            }
            if !verify_token(state.cfg.token.as_deref(), token_or_dash) {
                send_err(&mut stream, "bad_token").await;
                return;
            }
            handle_host_register(stream, (*device_id).to_string(), state, shutdown).await;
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
                send_err(&mut stream, "bad_token").await;
                return;
            }
            handle_dial(
                stream,
                peer_addr,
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
            if pending.tx.send(stream).is_err() {
                debug!(rendezvous_id = *rendezvous_id, "dialer gone before accept");
            }
        }
        _ => {
            send_err(&mut stream, "malformed").await;
        }
    }
}

async fn handle_host_register(
    mut stream: TcpStream,
    device_id: String,
    state: Arc<RelayState>,
    mut shutdown: watch::Receiver<bool>,
) {
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::channel::<String>(64);
    {
        let mut hosts = state.hosts.lock().expect("relay hosts");
        hosts.insert(device_id.clone(), HostEntry { conn_id, tx });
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
            res = read_line_bounded(&mut stream) => {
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
    }
}

async fn handle_dial(
    mut client_stream: TcpStream,
    peer_addr: SocketAddr,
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

    let (tx, rx) = oneshot::channel::<TcpStream>();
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

    let host_stream = tokio::select! {
        _ = shutdown.changed() => {
            drop(guard);
            return;
        }
        res = tokio::time::timeout(state.cfg.rendezvous_ttl, rx) => {
            drop(guard);
            match res {
                Ok(Ok(stream)) => stream,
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

    let mut host_stream = host_stream;
    let (res_c, res_h) = tokio::join!(
        write_line_timeout(&mut client_stream, b"TRLY1 OK\n", RELAY_HANDSHAKE_TIMEOUT),
        write_line_timeout(&mut host_stream, b"TRLY1 OK\n", RELAY_HANDSHAKE_TIMEOUT),
    );
    if res_c.is_err() || res_h.is_err() {
        debug!(%peer_addr, "relay OK write failed before bridge");
        return;
    }

    let _ = tokio::io::copy_bidirectional(&mut client_stream, &mut host_stream).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
}
