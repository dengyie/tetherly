// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Desktop Node blind-relay registration and incoming tunnel dispatch.

use super::*;
use crate::store::{save_relay_config, RelayConfig};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use std::time::Duration;
use tetherly_core::{CoreError, DeviceId, PathKind};
use tetherly_net::relay::{
    classify_relay_error, endpoint_transport_mode, relay_accept, relay_dial, relay_register,
    RelayChannel, RelayEndpoint, RelayFailureCategory, RelayStream, RELAY_HANDSHAKE_TIMEOUT,
};
use tetherly_net::session::SessionIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tracing::{debug, info, warn};

const RELAY_BACKOFF_MIN: Duration = Duration::from_secs(1);
const RELAY_BACKOFF_MAX: Duration = Duration::from_secs(30);
const RELAY_SYNTH_IP: [u8; 4] = [127, 254, 0, 1];
const RELAY_INCOMING_LIMIT: usize = 32;

static RELAY_PERSIST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayRuntimeStatus {
    pub connected: bool,
    pub transport_mode: Option<&'static str>,
    pub failure_category: Option<RelayFailureCategory>,
    pub last_error: Option<String>,
}

pub(crate) enum ChannelStream {
    Direct(TcpStream),
    Relay(RelayStream),
}

impl ChannelStream {
    pub(crate) fn configure_low_latency_input(&self) {
        match self {
            Self::Direct(tcp) => crate::platform::configure_low_latency_input_tcp(tcp),
            Self::Relay(s) => s.configure_low_latency(),
        }
    }

    pub(crate) fn configure_screen_tcp(&self) {
        match self {
            Self::Direct(tcp) => {
                let _ = tcp.set_nodelay(true);
            }
            Self::Relay(s) => s.configure_low_latency(),
        }
    }
}

impl AsyncRead for ChannelStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(s).poll_read(cx, buf),
            Self::Relay(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ChannelStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(s).poll_write(cx, buf),
            Self::Relay(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(s).poll_flush(cx),
            Self::Relay(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(s).poll_shutdown(cx),
            Self::Relay(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

impl tetherly_net::session::SessionIo for ChannelStream {
    fn configure_low_latency(&self) {
        match self {
            Self::Direct(tcp) => tetherly_net::session::configure_low_latency_tcp(tcp),
            Self::Relay(s) => s.configure_low_latency(),
        }
    }

    fn into_session_parts(
        self,
    ) -> (
        Box<dyn tetherly_net::codec::SessionRead>,
        Box<dyn AsyncWrite + Send + Unpin>,
    ) {
        match self {
            Self::Direct(s) => s.into_session_parts(),
            Self::Relay(s) => s.into_session_parts(),
        }
    }
}

impl Node {
    pub(super) fn active_relay_endpoint(&self) -> Option<(String, Option<String>)> {
        let cfg = self.shared.relay_config.lock().expect("relay_config");
        if !cfg.enabled {
            return None;
        }
        let addr = cfg
            .addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();
        Some((addr, cfg.token.clone()))
    }

    /// Dial a side-channel (`Screen`, `Input`, `File`, `Control`) using direct
    /// TCP when the peer is on `Lan`/`Overlay`, or `relay_dial` when `PathKind::Relay`.
    pub(crate) async fn dial_channel_stream(
        &self,
        peer: &DeviceId,
        channel: RelayChannel,
        direct_port: u16,
    ) -> Result<(ChannelStream, SocketAddr), tetherly_net::NetError> {
        let (path, addr) = {
            let live = self.shared.live.lock().expect("live");
            let Some(p) = live.get(peer) else {
                return Err(match channel {
                    RelayChannel::Screen => tetherly_net::NetError::ScreenRequiresTrust,
                    RelayChannel::Input => tetherly_net::NetError::InputRequiresTrust,
                    RelayChannel::File => tetherly_net::NetError::File("peer gone".into()),
                    RelayChannel::Control => tetherly_net::NetError::Handshake,
                });
            };
            (p.path, p.addr)
        };
        match path {
            PathKind::Lan | PathKind::Overlay => {
                if direct_port == 0 {
                    return Err(tetherly_net::NetError::Handshake);
                }
                let dest = SocketAddr::new(addr.ip(), direct_port);
                let timeout = match channel {
                    RelayChannel::File => tetherly_net::filechan::FILE_CONNECT_TIMEOUT,
                    _ => super::RECONNECT_CONNECT_TIMEOUT,
                };
                let stream = super::connect_with_timeout(dest, timeout).await?;
                Ok((ChannelStream::Direct(stream), dest))
            }
            PathKind::Relay => {
                let (relay_addr, relay_token) = self.active_relay_endpoint().ok_or_else(|| {
                    tetherly_net::NetError::Discovery("blind relay is not configured".into())
                })?;
                let (stream, peer_addr) = relay_dial(
                    &relay_addr,
                    peer.as_str(),
                    channel,
                    relay_token.as_deref(),
                    RELAY_HANDSHAKE_TIMEOUT,
                )
                .await?;
                Ok((ChannelStream::Relay(stream), peer_addr))
            }
        }
    }

    pub fn relay_config(&self) -> RelayConfig {
        self.shared
            .relay_config
            .lock()
            .expect("relay_config")
            .clone()
    }

    pub fn relay_runtime_status(&self) -> RelayRuntimeStatus {
        self.shared
            .relay_status
            .lock()
            .expect("relay_status")
            .clone()
    }

    pub fn relay_status_v1(&self) -> tetherly_api::RelayStatus {
        let cfg = self.shared.relay_config.lock().expect("relay_config");
        let st = self.shared.relay_status.lock().expect("relay_status");
        tetherly_api::RelayStatus {
            enabled: cfg.enabled,
            connected: st.connected,
            addr: cfg.addr.clone(),
            has_token: cfg
                .token
                .as_deref()
                .is_some_and(|token| !token.trim().is_empty()),
            last_error: st.last_error.clone(),
        }
    }

    pub fn set_relay_config(
        &self,
        patch: tetherly_api::RelayConfigPatch,
    ) -> Result<tetherly_api::RelayStatus, CoreError> {
        if patch.is_empty() {
            return Err(CoreError::InvalidConfig("patch sets no field".into()));
        }
        let _persist_guard = RELAY_PERSIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = self
            .shared
            .relay_config
            .lock()
            .expect("relay_config")
            .clone();

        if let Some(enabled) = patch.enabled {
            next.enabled = enabled;
        }
        if let Some(addr) = patch.addr {
            let trimmed = addr.trim();
            if trimmed.is_empty() {
                next.addr = None;
            } else {
                if trimmed.len() > 256
                    || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(CoreError::InvalidConfig("invalid relay addr".into()));
                }
                RelayEndpoint::parse(trimmed)
                    .map_err(|_| CoreError::InvalidConfig("invalid relay addr".into()))?;
                next.addr = Some(trimmed.to_string());
            }
        }
        if let Some(token) = patch.token {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                next.token = None;
            } else {
                if trimmed.len() > 128
                    || trimmed == "-"
                    || !trimmed.bytes().all(|b| b.is_ascii_graphic())
                {
                    return Err(CoreError::InvalidConfig("invalid relay token".into()));
                }
                next.token = Some(trimmed.to_string());
            }
        }
        if next.enabled && next.addr.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return Err(CoreError::InvalidConfig(
                "relay addr is required when enabled".into(),
            ));
        }

        save_relay_config(&self.shared.cfg.data_dir, &next)
            .map_err(|e| CoreError::File(e.to_string()))?;

        let status_config = next.clone();
        {
            let mut config = self.shared.relay_config.lock().expect("relay_config");
            *config = next;
        }
        let next_mode = status_config
            .addr
            .as_deref()
            .and_then(endpoint_transport_mode);
        let was_connected = {
            let mut st = self.shared.relay_status.lock().expect("relay_status");
            let prev = st.connected;
            st.connected = false;
            st.transport_mode = next_mode;
            st.failure_category = None;
            st.last_error = None;
            prev
        };
        if was_connected {
            self.emit(UiEvent::Status {
                message: "relay_status: reconnecting".to_string(),
            });
        }
        self.emit(UiEvent::RelayStatusChanged {
            enabled: status_config.enabled,
            connected: false,
            transport_mode: next_mode.map(str::to_string),
            failure_category: None,
            timestamp_ms: self.shared.clock.unix_ms(),
        });
        self.shared.relay_notify.notify_one();
        Ok(tetherly_api::RelayStatus {
            enabled: status_config.enabled,
            connected: false,
            addr: status_config.addr,
            has_token: status_config
                .token
                .as_deref()
                .is_some_and(|token| !token.trim().is_empty()),
            last_error: None,
        })
    }

    pub(super) fn next_relay_synth_addr(&self) -> SocketAddr {
        let seq = self.shared.relay_synth_seq.fetch_add(1, Ordering::Relaxed);
        let port = 20000u16 + (seq % 40000) as u16;
        SocketAddr::from((RELAY_SYNTH_IP, port))
    }

    pub(super) fn spawn_relay(&self) {
        let node = self.clone_handle();
        let notify = self.shared.relay_notify.clone();
        let relay_admission = Arc::new(tokio::sync::Semaphore::new(RELAY_INCOMING_LIMIT));
        tokio::spawn(async move {
            let mut stop = node.shared.shutdown.subscribe();
            let mut backoff = RELAY_BACKOFF_MIN;

            loop {
                if *stop.borrow() {
                    break;
                }
                let cfg = node
                    .shared
                    .relay_config
                    .lock()
                    .expect("relay_config")
                    .clone();
                let addr = cfg
                    .addr
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                let Some(relay_addr) = addr.filter(|_| cfg.enabled) else {
                    let changed = {
                        let mut st = node.shared.relay_status.lock().expect("relay_status");
                        let was_active = st.connected
                            || st.last_error.is_some()
                            || st.failure_category.is_some()
                            || st.transport_mode.is_some();
                        st.connected = false;
                        st.transport_mode = None;
                        st.failure_category = None;
                        st.last_error = None;
                        was_active
                    };
                    if changed {
                        node.emit(UiEvent::Status {
                            message: "relay_status: disabled".to_string(),
                        });
                        node.emit(UiEvent::RelayStatusChanged {
                            enabled: false,
                            connected: false,
                            transport_mode: None,
                            failure_category: None,
                            timestamp_ms: node.shared.clock.unix_ms(),
                        });
                    }
                    backoff = RELAY_BACKOFF_MIN;
                    tokio::select! {
                        _ = stop.changed() => {
                            if *stop.borrow() {
                                break;
                            }
                        }
                        _ = notify.notified() => {}
                    }
                    continue;
                };

                let device_id = node.shared.identity.device_id().to_string();
                let token = cfg.token.clone();

                let reg_res = tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() {
                            break;
                        }
                        continue;
                    }
                    _ = notify.notified() => {
                        {
                            let mut st = node.shared.relay_status.lock().expect("relay_status");
                            st.connected = false;
                        }
                        backoff = RELAY_BACKOFF_MIN;
                        continue;
                    }
                    res = relay_register(&relay_addr, &device_id, token.as_deref(), RELAY_HANDSHAKE_TIMEOUT) => res,
                };

                match reg_res {
                    Ok(mut ctrl) => {
                        let mode = endpoint_transport_mode(&relay_addr);
                        let config_is_current = {
                            let current = node.shared.relay_config.lock().expect("relay_config");
                            if *current != cfg {
                                false
                            } else {
                                let mut st = node.shared.relay_status.lock().expect("relay_status");
                                st.connected = true;
                                st.transport_mode = mode;
                                st.failure_category = None;
                                st.last_error = None;
                                true
                            }
                        };
                        if !config_is_current {
                            debug!(%relay_addr, "discarding relay registration for stale config");
                            backoff = RELAY_BACKOFF_MIN;
                            continue;
                        }
                        info!(%relay_addr, %device_id, transport = mode.unwrap_or("unknown"), "relay registered");
                        node.emit(UiEvent::Status {
                            message: format!("relay_status: connected addr={relay_addr}"),
                        });
                        node.emit(UiEvent::RelayStatusChanged {
                            enabled: true,
                            connected: true,
                            transport_mode: mode.map(str::to_string),
                            failure_category: None,
                            timestamp_ms: node.shared.clock.unix_ms(),
                        });
                        backoff = RELAY_BACKOFF_MIN;

                        let mut config_changed = false;
                        loop {
                            tokio::select! {
                                _ = stop.changed() => {
                                    if *stop.borrow() {
                                        return;
                                    }
                                }
                                _ = notify.notified() => {
                                    config_changed = true;
                                    let was_connected = {
                                        let mut st = node.shared.relay_status.lock().expect("relay_status");
                                        let prev = st.connected;
                                        st.connected = false;
                                        prev
                                    };
                                    if was_connected {
                                        node.emit(UiEvent::Status {
                                            message: format!("relay_status: disconnected addr={relay_addr} reason=config_changed"),
                                        });
                                        node.emit(UiEvent::RelayStatusChanged {
                                            enabled: true,
                                            connected: false,
                                            transport_mode: mode.map(str::to_string),
                                            failure_category: None,
                                            timestamp_ms: node.shared.clock.unix_ms(),
                                        });
                                    }
                                    break;
                                }
                                incoming = ctrl.next_incoming() => {
                                    match incoming {
                                        Ok((rendezvous_id, channel)) => {
                                            let Ok(permit) =
                                                relay_admission.clone().try_acquire_owned()
                                            else {
                                                warn!(
                                                    %relay_addr,
                                                    %rendezvous_id,
                                                    ?channel,
                                                    "relay incoming concurrency limit reached; dropping"
                                                );
                                                continue;
                                            };
                                            let n = node.clone_handle();
                                            let r_addr = relay_addr.clone();
                                            let r_tok = token.clone();
                                            tokio::spawn(async move {
                                                n.handle_relay_incoming_permitted(
                                                    r_addr,
                                                    rendezvous_id,
                                                    channel,
                                                    r_tok,
                                                    permit,
                                                )
                                                .await;
                                            });
                                        }
                                        Err(e) => {
                                            let category = classify_relay_error(&e);
                                            warn!(%relay_addr, category = category.as_str(), %e, "relay control closed");
                                            {
                                                let mut st = node.shared.relay_status.lock().expect("relay_status");
                                                st.connected = false;
                                                st.transport_mode = mode;
                                                st.failure_category = Some(category);
                                                st.last_error = Some(format!("[{}] {e}", category.as_str()));
                                            }
                                            node.emit(UiEvent::Status {
                                                message: format!("relay_status: disconnected addr={relay_addr} error={e}"),
                                            });
                                            node.emit(UiEvent::RelayStatusChanged {
                                                enabled: true,
                                                connected: false,
                                                transport_mode: mode.map(str::to_string),
                                                failure_category: Some(category.as_str().to_string()),
                                                timestamp_ms: node.shared.clock.unix_ms(),
                                            });
                                            break;
                                        }
                                    }
                                }
                            }
                        }

                        if config_changed {
                            backoff = RELAY_BACKOFF_MIN;
                            continue;
                        }
                    }
                    Err(e) => {
                        let category = classify_relay_error(&e);
                        let mode = endpoint_transport_mode(&relay_addr);
                        debug!(%relay_addr, category = category.as_str(), %e, "relay registration failed");
                        let next_err = format!("[{}] {e}", category.as_str());
                        let (config_is_current, state_changed) = {
                            let current = node.shared.relay_config.lock().expect("relay_config");
                            if *current != cfg {
                                (false, false)
                            } else {
                                let mut st = node.shared.relay_status.lock().expect("relay_status");
                                let changed = st.connected
                                    || st.transport_mode != mode
                                    || st.failure_category != Some(category)
                                    || st.last_error.as_deref() != Some(next_err.as_str());
                                st.connected = false;
                                st.transport_mode = mode;
                                st.failure_category = Some(category);
                                st.last_error = Some(next_err);
                                (true, changed)
                            }
                        };
                        if config_is_current {
                            node.emit(UiEvent::Status {
                                message: format!("relay_status: error addr={relay_addr} error={e}"),
                            });
                            if state_changed {
                                node.emit(UiEvent::RelayStatusChanged {
                                    enabled: true,
                                    connected: false,
                                    transport_mode: mode.map(str::to_string),
                                    failure_category: Some(category.as_str().to_string()),
                                    timestamp_ms: node.shared.clock.unix_ms(),
                                });
                            }
                        } else {
                            backoff = RELAY_BACKOFF_MIN;
                            continue;
                        }
                    }
                }

                tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() {
                            break;
                        }
                    }
                    _ = notify.notified() => {
                        backoff = RELAY_BACKOFF_MIN;
                    }
                    _ = tokio::time::sleep(backoff) => {
                        backoff = (backoff * 2).min(RELAY_BACKOFF_MAX);
                    }
                }
            }
        });
    }

    #[cfg_attr(not(test), allow(dead_code))]
    async fn handle_relay_incoming(
        &self,
        relay_addr: String,
        rendezvous_id: String,
        channel: RelayChannel,
        token: Option<String>,
        relay_admission: Arc<tokio::sync::Semaphore>,
    ) {
        let mut stop = self.shared.shutdown.subscribe();
        let permit = tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut stop) => return,
            permit = relay_admission.acquire_owned() => match permit {
                Ok(p) => p,
                Err(_) => return,
            },
        };
        self.handle_relay_incoming_permitted(relay_addr, rendezvous_id, channel, token, permit)
            .await;
    }

    async fn handle_relay_incoming_permitted(
        &self,
        relay_addr: String,
        rendezvous_id: String,
        channel: RelayChannel,
        token: Option<String>,
        _relay_permit: tokio::sync::OwnedSemaphorePermit,
    ) {
        let mut stop = self.shared.shutdown.subscribe();
        let stream = tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut stop) => {
                debug!(%relay_addr, %rendezvous_id, ?channel, "relay accept cancelled on shutdown");
                return;
            }
            accepted = relay_accept(
                &relay_addr,
                &rendezvous_id,
                token.as_deref(),
                RELAY_HANDSHAKE_TIMEOUT,
            ) => match accepted {
                Ok(s) => s,
                Err(e) => {
                    debug!(%relay_addr, %rendezvous_id, ?channel, %e, "relay accept failed");
                    return;
                }
            }
        };
        let synth_addr = self.next_relay_synth_addr();
        let res = tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut stop) => return,
            res = async {
                match channel {
                    RelayChannel::Control => self.accept_one_relayed(stream, synth_addr).await,
                    RelayChannel::Screen => self.accept_screen(stream, synth_addr).await,
                    RelayChannel::Input => self.accept_input(stream, synth_addr).await,
                    RelayChannel::File => {
                        let permit = match self.shared.file_admission.clone().acquire_owned().await
                        {
                            Ok(p) => p,
                            Err(_) => return Ok(()),
                        };
                        let _permit = permit;
                        self.accept_file_or_reverse_pull(stream, synth_addr).await
                    }
                }
            } => res,
        };
        if let Err(e) = res {
            debug!(%synth_addr, ?channel, %e, "relayed channel finished with error");
        }
    }

    pub(super) fn is_relay_synth_addr(addr: SocketAddr) -> bool {
        addr.ip() == std::net::IpAddr::V4(std::net::Ipv4Addr::from(RELAY_SYNTH_IP))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use tetherly_core::dedup::TCP_PER_IP_BURST;
    use tokio::net::TcpListener;

    #[test]
    fn relay_synth_addr_uses_fixed_ip_and_throttles_in_tcp_limiter() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("relay-synth-throttle");
        let fixed_ip = IpAddr::V4(Ipv4Addr::from(RELAY_SYNTH_IP));
        let burst = TCP_PER_IP_BURST as usize;
        let mut seen_ports = std::collections::HashSet::new();

        for i in 0..(burst + 10) {
            let addr = node.next_relay_synth_addr();
            assert_eq!(addr.ip(), fixed_ip, "synthetic IP must stay fixed");
            assert!(
                (20000..60000).contains(&addr.port()),
                "synthetic port {} out of expected ephemeral range",
                addr.port()
            );
            seen_ports.insert(addr.port());

            let allowed = node
                .shared
                .tcp_limiter
                .lock()
                .expect("tcp_limiter")
                .allow(addr.ip(), 1_000);
            if i < burst {
                assert!(allowed, "connection {i} within burst should be allowed");
            } else {
                assert!(
                    !allowed,
                    "connection {i} past burst must be throttled on fixed relay synthetic IP"
                );
            }
        }
        assert_eq!(seen_ports.len(), burst + 10);
        assert_eq!(
            node.shared.tcp_limiter.lock().expect("tcp_limiter").len(),
            1,
            "all relayed connections must share a single TcpLimiter entry"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn handle_relay_incoming_respects_semaphore_and_cancels_on_shutdown() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("relay-incoming-shutdown");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        // Accept TCP socket silently without answering relay_accept handshake so
        // `relay_accept` would normally block until RELAY_HANDSHAKE_TIMEOUT.
        let _srv = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock);
            }
        });

        let sem = Arc::new(tokio::sync::Semaphore::new(1));
        let held_permit = sem.clone().acquire_owned().await.unwrap();

        let n1 = node.clone_handle();
        let addr1 = addr.clone();
        let sem1 = sem.clone();
        let blocked_task = tokio::spawn(async move {
            n1.handle_relay_incoming(
                addr1,
                "rv-blocked".into(),
                RelayChannel::Control,
                None,
                sem1,
            )
            .await;
        });

        // Release permit so the task enters `relay_accept` and stalls on the silent server.
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(held_permit);

        let n2 = node.clone_handle();
        let sem2 = sem.clone();
        let queued_task = tokio::spawn(async move {
            n2.handle_relay_incoming(addr, "rv-queued".into(), RelayChannel::Screen, None, sem2)
                .await;
        });
        tokio::time::sleep(Duration::from_millis(30)).await;

        node.shutdown();
        tokio::time::timeout(Duration::from_secs(2), async {
            blocked_task.await.unwrap();
            queued_task.await.unwrap();
        })
        .await
        .expect("shutdown must cancel relay_accept and waiting semaphore tasks promptly");
        assert_eq!(sem.available_permits(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn desktop_to_desktop_blind_relay_e2e_control_screen_input_file_and_folder() {
        struct CountingRelayScreenSource {
            tick: std::sync::atomic::AtomicU8,
        }
        impl tetherly_core::ScreenSource for CountingRelayScreenSource {
            fn grab(&self) -> Result<Option<tetherly_core::ScreenFrame>, CoreError> {
                let n = self.tick.fetch_add(1, Ordering::Relaxed);
                let rect = tetherly_core::ScreenRect::new(0, 0, 64, 64)?;
                Ok(Some(tetherly_core::ScreenFrame::raw(
                    u64::from(n) + 1,
                    rect,
                    tetherly_core::PixelFormat::Rgba8,
                    vec![n.wrapping_mul(17).wrapping_add(1); 64 * 64 * 4],
                )?))
            }
        }

        let relay_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay_listener.local_addr().unwrap().to_string();
        let (relay_stop_tx, relay_stop_rx) = tokio::sync::watch::channel(false);
        let relay_task = tokio::spawn(async move {
            let cfg = tetherly_net::relay::RelayServerConfig {
                token: Some("w3-relay-e2e".into()),
                ..Default::default()
            };
            let _ = tetherly_net::relay::run_relay_server(relay_listener, cfg, relay_stop_rx).await;
        });

        let mut rnd = [0u8; 8];
        getrandom::getrandom(&mut rnd).unwrap();
        let nonce = u64::from_le_bytes(rnd);
        let dir_h = std::env::temp_dir().join(format!("tetherly-relay-e2e-h-{nonce:x}"));
        let dir_v = std::env::temp_dir().join(format!("tetherly-relay-e2e-v-{nonce:x}"));
        std::fs::create_dir_all(&dir_h).unwrap();
        std::fs::create_dir_all(&dir_v).unwrap();

        let mk_cfg = |dir: std::path::PathBuf,
                      name: &str,
                      src: Option<Arc<dyn tetherly_core::ScreenSource>>| {
            NodeConfig {
                data_dir: dir,
                name: name.into(),
                platform: "windows".into(),
                control_port: 0,
                file_port: 0,
                input_port: 0,
                screen_port: 0,
                advertise: false,
                memory_clip: true,
                memory_notifier: true,
                loopback_only: true,
                reconnect: false,
                ui_port: 0,
                screen_source: src,
                relay: RelayConfig {
                    enabled: true,
                    addr: Some(relay_addr.clone()),
                    token: Some("w3-relay-e2e".into()),
                },
                ..NodeConfig::default()
            }
        };

        let host = Node::start(mk_cfg(
            dir_h.clone(),
            "desktop-host",
            Some(Arc::new(CountingRelayScreenSource {
                tick: std::sync::atomic::AtomicU8::new(0),
            })),
        ))
        .unwrap();
        let visitor = Node::start(mk_cfg(dir_v.clone(), "desktop-visitor", None)).unwrap();

        host.spawn_listeners().await.unwrap();
        visitor.spawn_listeners().await.unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (!host.relay_status_v1().connected || !visitor.relay_status_v1().connected)
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(host.relay_status_v1().connected);
        assert!(visitor.relay_status_v1().connected);

        // Disable direct TCP listeners completely so only blind-relay paths can work.
        for (_, h) in host.shared.bound_listener_handles.lock().unwrap().drain() {
            h.abort();
        }
        for (_, h) in visitor
            .shared
            .bound_listener_handles
            .lock()
            .unwrap()
            .drain()
        {
            h.abort();
        }

        let host_id = host.identity().device_id().clone();
        let visitor_id = visitor.identity().device_id().clone();
        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        host.set_pin(pin);

        // 1. Control channel pairing + session strictly via blind relay.
        visitor
            .dial_peer_with_pin(host_id.as_str(), Some(pin))
            .await
            .expect("Control dial via blind relay must succeed with direct TCP disabled");

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (host.live_peers().is_empty()
            || visitor.live_peers().is_empty()
            || !host
                .live_peers()
                .iter()
                .any(|p| p.caps.iter().any(|c| c == tetherly_core::FILE_STREAM_CAP)))
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(host.live_peers()[0].path, PathKind::Relay);
        assert_eq!(visitor.live_peers()[0].path, PathKind::Relay);
        assert!(host.routes().is_empty());
        assert!(visitor.routes().is_empty());

        // 2. Screen channel over blind relay (`open_screen` -> `RelayChannel::Screen`).
        visitor
            .open_screen(&host_id)
            .await
            .expect("open_screen via blind relay");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while host.screen_state() != tetherly_core::ScreenState::Requested
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(host.screen_state(), tetherly_core::ScreenState::Requested);
        host.screen_allow();
        visitor.screen_start().await.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while visitor.screen_rx_stats().received == 0 && std::time::Instant::now() < deadline {
            if host.screen_is_streaming() {
                let _ = host.screen_send_frame().await;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            visitor.screen_rx_stats().received > 0,
            "visitor must receive screen frames over blind relay"
        );
        visitor.screen_stop_reported().await.unwrap();

        // 3. Input channel over blind relay (`open_input` -> `RelayChannel::Input`).
        visitor
            .open_input(&host_id)
            .await
            .expect("open_input via blind relay");
        visitor
            .input_tunnel_attach(
                host_id.as_str(),
                Some(tetherly_core::DisplayEdge::Right),
                None,
                None,
            )
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while (host.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Target)
            || !visitor.input_channel_open_sync())
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            host.active_tunnel_role(),
            Some(tetherly_core::InputTunnelRole::Target)
        );
        let _ = visitor.drive_input(100, 10, 100, 50);
        visitor.drive_input_key(0x1E, true).unwrap();
        visitor.drive_input_key(0x1E, false).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let sink = host.input_sink_snapshot();
            if sink.applied.iter().any(|k| {
                matches!(
                    k,
                    tetherly_core::InputKind::Key {
                        code: 0x1E,
                        down: true,
                        ..
                    }
                )
            }) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("relayed input key never arrived on host: {sink:?}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 4a. File push over blind relay (`RelayChannel::File`).
        let staged_dir = host.send_staging_dir();
        std::fs::create_dir_all(&staged_dir).unwrap();
        let staged_file = staged_dir.join("relay-e2e.bin");
        let file_bytes = b"blind-relay-desktop-file-payload-12345".repeat(64);
        std::fs::write(&staged_file, &file_bytes).unwrap();
        let file_tid = host
            .offer_and_send_file(&visitor_id, &staged_file, Some("relay-e2e.bin"))
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !visitor
            .offered_files()
            .iter()
            .any(|o| o.transfer_id == file_tid)
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        visitor.user_accept_file(&file_tid).await.unwrap();
        let expected_file = dir_v.join("inbox").join("relay-e2e.bin");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (!expected_file.exists()
            || visitor
                .transfer_by_id(&file_tid)
                .is_none_or(|t| t.phase != crate::runtime::TransferPhase::Completed))
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(std::fs::read(&expected_file).unwrap(), file_bytes);

        // 4b. Streamed folder bundle over blind relay (`RelayChannel::File`).
        let src_folder = staged_dir.join("relay-folder");
        std::fs::create_dir_all(src_folder.join("sub")).unwrap();
        std::fs::write(src_folder.join("sub/note.txt"), b"folder-via-relay").unwrap();
        let folder_tid = host
            .offer_and_send_folder(&visitor_id, &src_folder)
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !visitor
            .offered_files()
            .iter()
            .any(|o| o.transfer_id == folder_tid)
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        visitor.user_accept_file(&folder_tid).await.unwrap();
        let inbox = dir_v.join("inbox");
        let folder_file = inbox.join("relay-folder").join("sub").join("note.txt");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (!folder_file.exists()
            || visitor
                .transfer_by_id(&folder_tid)
                .is_none_or(|t| t.phase != crate::runtime::TransferPhase::Completed))
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(std::fs::read(&folder_file).unwrap(), b"folder-via-relay");
        let leftovers: Vec<_> = std::fs::read_dir(&inbox)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".part") || n.ends_with(".unpack"))
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");

        host.shutdown();
        visitor.shutdown();
        let _ = relay_stop_tx.send(true);
        let _ = relay_task.await;
        let _ = std::fs::remove_dir_all(&dir_h);
        let _ = std::fs::remove_dir_all(&dir_v);
    }

    #[tokio::test]
    async fn channel_stream_configure_low_latency_sets_nodelay_for_relay() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (c, s) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let tcp = c.unwrap();
        let _server = s.unwrap();
        tcp.set_nodelay(false).unwrap();
        let ch = ChannelStream::Relay(RelayStream::Plain(tcp));
        ch.configure_low_latency();
        let ChannelStream::Relay(RelayStream::Plain(ref inner)) = ch else {
            unreachable!();
        };
        assert!(inner.nodelay().unwrap());
    }

    #[tokio::test]
    async fn relay_runtime_status_tracks_mode_category_and_emits_settings_event() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("relay-telemetry-status");
        node.spawn_relay();
        let mut rx = node.shared.events.subscribe();

        // Bind then close a port so relay registration fails deterministically without any token leak.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = closed.local_addr().unwrap();
        drop(closed);

        let secret = "super-secret-relay-token-xyz";
        node.set_relay_config(tetherly_api::RelayConfigPatch {
            enabled: Some(true),
            addr: Some(format!("relay+tls://127.0.0.1:{}", dead_addr.port())),
            token: Some(secret.into()),
        })
        .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        loop {
            let st = node.relay_runtime_status();
            if st.failure_category.is_some() {
                assert_eq!(st.transport_mode, Some("tls"));
                assert!(!st.connected);
                let v1 = node.relay_status_v1();
                let err_msg = v1.last_error.as_deref().unwrap_or("");
                assert!(err_msg.starts_with('['));
                assert!(
                    !err_msg.contains(secret),
                    "token must never appear in last_error"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for relay failure classification"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let mut saw_settings_ev = false;
        while let Ok(ev) = rx.try_recv() {
            if let UiEvent::RelayStatusChanged {
                transport_mode,
                failure_category,
                ..
            } = ev
            {
                if transport_mode.as_deref() == Some("tls") && failure_category.is_some() {
                    saw_settings_ev = true;
                }
            }
        }
        assert!(
            saw_settings_ev,
            "expected RelayStatusChanged event for Topic::Settings"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
