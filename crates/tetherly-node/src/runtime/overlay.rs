// SPDX-License-Identifier: Apache-2.0 OR MIT
//! EasyTier overlay sidecar status and lifecycle.

use super::*;
use crate::events::UiEvent;
use crate::lan::bind_overlay;
use crate::sidecar::{self, OverlayStatus};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use tetherly_core::OVERLAY_PROBE_MS;
use tracing::{debug, info};

impl Node {
    pub fn overlay_enabled(&self) -> bool {
        self.shared.cfg.overlay.enabled
    }

    pub fn overlay_status(&self) -> OverlayStatus {
        self.shared.overlay.lock().expect("overlay").clone()
    }

    pub(super) fn spawn_overlay(&self) {
        if !self.shared.cfg.loopback_only {
            let overlay_addrs =
                sidecar::overlay_bind_addrs(&self.shared.cfg.overlay, self.shared.cfg.control_port);
            let overlay_file =
                sidecar::overlay_bind_addrs(&self.shared.cfg.overlay, self.shared.cfg.file_port);
            let overlay_input =
                sidecar::overlay_bind_addrs(&self.shared.cfg.overlay, self.shared.cfg.input_port);
            let overlay_screen =
                sidecar::overlay_bind_addrs(&self.shared.cfg.overlay, self.shared.cfg.screen_port);
            let node = self.clone_handle();
            tokio::spawn(async move {
                for l in bind_overlay(&overlay_addrs).await {
                    let addr = l.local_addr().ok();
                    if let Some(a) = addr {
                        node.record_bound_listener(a);
                    }
                    let handle = node_accept_loop(
                        node.clone_handle(),
                        l,
                        "overlay control",
                        |n, s, a| async move { n.accept_one(s, a).await },
                    );
                    node.record_listener_handle(addr, handle);
                }
                for l in bind_overlay(&overlay_file).await {
                    let addr = l.local_addr().ok();
                    if let Some(a) = addr {
                        node.record_bound_listener(a);
                    }
                    let handle = node_file_accept_loop(
                        node.clone_handle(),
                        l,
                        "overlay file",
                        |n, s, a| async move { n.accept_file_or_reverse_pull(s, a).await },
                    );
                    node.record_listener_handle(addr, handle);
                }
                for l in bind_overlay(&overlay_input).await {
                    let addr = l.local_addr().ok();
                    if let Some(a) = addr {
                        node.record_bound_listener(a);
                    }
                    let handle = node_accept_loop(
                        node.clone_handle(),
                        l,
                        "overlay input",
                        |n, s, a| async move { n.accept_input(s, a).await },
                    );
                    node.record_listener_handle(addr, handle);
                }
                for l in bind_overlay(&overlay_screen).await {
                    let addr = l.local_addr().ok();
                    if let Some(a) = addr {
                        node.record_bound_listener(a);
                    }
                    let handle = node_accept_loop(
                        node.clone_handle(),
                        l,
                        "overlay screen",
                        |n, s, a| async move { n.accept_screen(s, a).await },
                    );
                    node.record_listener_handle(addr, handle);
                }
            });
        }
        let node = self.clone_handle();
        tokio::spawn(async move {
            node.overlay_scan_loop().await;
        });
    }

    pub(super) fn spawn_lan_listener_reconcile(&self) {
        let node = self.clone_handle();
        tokio::spawn(async move {
            let mut stop = node.shared.shutdown.subscribe();
            loop {
                tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(15)) => {
                        if *stop.borrow() {
                            break;
                        }
                        node.reconcile_listeners().await;
                    }
                }
            }
        });
    }

    pub(super) async fn overlay_scan_loop(&self) {
        const MAX_OVERLAY_PEER_CACHE: usize = 256;
        let mut stop = self.shared.shutdown.subscribe();
        let mut last_present = false;
        let mut last_peers: Vec<std::net::Ipv4Addr> = Vec::new();
        loop {
            if *stop.borrow() {
                break;
            }
            let st = sidecar::discover(&self.shared.cfg.overlay).await;
            self.reconcile_listeners().await;
            let present = st.present;
            {
                *self.shared.overlay.lock().expect("overlay") = st.clone();
            }
            let state_changed = present != last_present || st.peers != last_peers;
            if present != last_present {
                last_present = present;
                self.emit(UiEvent::Overlay {
                    present,
                    lan_only: !present,
                });
                self.emit(UiEvent::OverlayStateChanged {
                    present,
                    source: format!("{:?}", st.source),
                    local_ips: st.local_ips.iter().map(|ip| ip.to_string()).collect(),
                    peer_count: st.peers.len(),
                });
                if !present {
                    info!("overlay down; LAN only");
                } else {
                    info!(peers = st.peers.len(), "overlay peers");
                }
            }
            last_peers.clone_from(&st.peers);
            let live = self.live_peers();
            let live_ips: Vec<IpAddr> = live.iter().map(|p| p.addr.ip()).collect();
            let live_ids: std::collections::HashSet<tetherly_core::DeviceId> =
                live.iter().map(|p| p.device_id.clone()).collect();
            let port = self.control_port();
            let now = std::time::Instant::now();
            let mut probed_any = false;

            // 1. Explicit configured overlay targets (tests / static overrides):
            //    operator-supplied unicast targets honor armed pairing PINs and skip backoff.
            for addr in self.shared.cfg.overlay.extra_peers.clone() {
                if self.already_live_on_ip(addr) {
                    continue;
                }
                probed_any = true;
                if let Err(e) = self.dial(addr).await {
                    debug!(%e, %addr, "overlay extra_peer dial");
                }
            }

            // 2. Discovered EasyTier mesh peers: skip peers already live on LAN
            //    or Overlay via cached DeviceId, and back off non-Tetherly VPS nodes.
            for ip in &st.peers {
                if live_ips.contains(&IpAddr::V4(*ip)) {
                    continue;
                }
                let skip = {
                    let cache = self
                        .shared
                        .overlay_peer_cache
                        .lock()
                        .expect("overlay_peer_cache");
                    match cache.get(ip) {
                        Some(super::OverlayPeerScanEntry::KnownPeer(id)) => live_ids.contains(id),
                        Some(super::OverlayPeerScanEntry::Backoff { retry_after, .. }) => {
                            now < *retry_after
                        }
                        None => false,
                    }
                };
                if skip {
                    continue;
                }
                let addr = SocketAddr::from((*ip, port));
                if self.already_live_on_ip(addr) {
                    continue;
                }
                probed_any = true;
                match self.dial_overlay_probe(addr).await {
                    Ok(Some(peer_id)) => {
                        let mut cache = self
                            .shared
                            .overlay_peer_cache
                            .lock()
                            .expect("overlay_peer_cache");
                        if !cache.contains_key(ip) && cache.len() >= MAX_OVERLAY_PEER_CACHE {
                            if let Some(evict) = cache
                                .iter()
                                .find(|(_, v)| {
                                    matches!(v, super::OverlayPeerScanEntry::Backoff { .. })
                                })
                                .or_else(|| cache.iter().next())
                                .map(|(k, _)| *k)
                            {
                                cache.remove(&evict);
                            }
                        }
                        cache.insert(*ip, super::OverlayPeerScanEntry::KnownPeer(peer_id));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        debug!(%e, %addr, "overlay dial");
                        let mut cache = self
                            .shared
                            .overlay_peer_cache
                            .lock()
                            .expect("overlay_peer_cache");
                        let prev_fails = match cache.get(ip) {
                            Some(super::OverlayPeerScanEntry::Backoff { fails, .. }) => *fails,
                            // Known Tetherly peer temporarily offline: gentle 10s retry.
                            Some(super::OverlayPeerScanEntry::KnownPeer(_)) => {
                                continue;
                            }
                            None => 0,
                        };
                        if !cache.contains_key(ip) && cache.len() >= MAX_OVERLAY_PEER_CACHE {
                            if let Some(evict) = cache
                                .iter()
                                .find(|(_, v)| {
                                    matches!(v, super::OverlayPeerScanEntry::Backoff { .. })
                                })
                                .or_else(|| cache.iter().next())
                                .map(|(k, _)| *k)
                            {
                                cache.remove(&evict);
                            }
                        }
                        let fails = prev_fails.saturating_add(1).min(4);
                        let secs = (10u64 << (fails - 1)).min(60);
                        cache.insert(
                            *ip,
                            super::OverlayPeerScanEntry::Backoff {
                                fails,
                                retry_after: std::time::Instant::now() + Duration::from_secs(secs),
                            },
                        );
                    }
                }
            }
            let base_ms = OVERLAY_PROBE_MS.max(5_000);
            let wait_ms = if !state_changed && !probed_any {
                base_ms.max(20_000)
            } else {
                base_ms
            };
            tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
            }
        }
    }
}
