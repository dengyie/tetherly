// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Desktop Node blind-relay registration and incoming tunnel dispatch.

use super::*;
use crate::store::{save_relay_config, RelayConfig};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tetherly_core::CoreError;
use tetherly_net::relay::{
    relay_accept, relay_register, RelayChannel, RelayEndpoint, RELAY_HANDSHAKE_TIMEOUT,
};
use tracing::{debug, info, warn};

const RELAY_BACKOFF_MIN: Duration = Duration::from_secs(1);
const RELAY_BACKOFF_MAX: Duration = Duration::from_secs(30);
const RELAY_SYNTH_IP: [u8; 4] = [127, 254, 0, 1];
const RELAY_INCOMING_LIMIT: usize = 32;

static RELAY_PERSIST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayRuntimeStatus {
    pub connected: bool,
    pub last_error: Option<String>,
}

impl Node {
    pub fn relay_config(&self) -> RelayConfig {
        self.shared
            .relay_config
            .lock()
            .expect("relay_config")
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
        let was_connected = {
            let mut st = self.shared.relay_status.lock().expect("relay_status");
            let prev = st.connected;
            st.connected = false;
            st.last_error = None;
            prev
        };
        if was_connected {
            self.emit(UiEvent::Status {
                message: "relay_status: reconnecting".to_string(),
            });
        }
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
                        let was_active = st.connected || st.last_error.is_some();
                        st.connected = false;
                        st.last_error = None;
                        was_active
                    };
                    if changed {
                        node.emit(UiEvent::Status {
                            message: "relay_status: disabled".to_string(),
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
                        let config_is_current = {
                            let current = node.shared.relay_config.lock().expect("relay_config");
                            if *current != cfg {
                                false
                            } else {
                                let mut st = node.shared.relay_status.lock().expect("relay_status");
                                st.connected = true;
                                st.last_error = None;
                                true
                            }
                        };
                        if !config_is_current {
                            debug!(%relay_addr, "discarding relay registration for stale config");
                            backoff = RELAY_BACKOFF_MIN;
                            continue;
                        }
                        info!(%relay_addr, %device_id, "relay registered");
                        node.emit(UiEvent::Status {
                            message: format!("relay_status: connected addr={relay_addr}"),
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
                                            warn!(%relay_addr, %e, "relay control closed");
                                            {
                                                let mut st = node.shared.relay_status.lock().expect("relay_status");
                                                st.connected = false;
                                                st.last_error = Some(e.to_string());
                                            }
                                            node.emit(UiEvent::Status {
                                                message: format!("relay_status: disconnected addr={relay_addr} error={e}"),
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
                        debug!(%relay_addr, %e, "relay registration failed");
                        let config_is_current = {
                            let current = node.shared.relay_config.lock().expect("relay_config");
                            if *current != cfg {
                                false
                            } else {
                                let mut st = node.shared.relay_status.lock().expect("relay_status");
                                st.connected = false;
                                st.last_error = Some(e.to_string());
                                true
                            }
                        };
                        if config_is_current {
                            node.emit(UiEvent::Status {
                                message: format!("relay_status: error addr={relay_addr} error={e}"),
                            });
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
}
