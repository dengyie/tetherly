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

    pub(super) fn is_self_overlay_addr(
        &self,
        addr: SocketAddr,
        local_overlay_ips: &[std::net::Ipv4Addr],
    ) -> bool {
        if self
            .shared
            .bound_listen_addrs
            .lock()
            .expect("bound_listen_addrs")
            .contains(&addr)
        {
            return true;
        }
        let control_port = self.control_port();
        if control_port != 0 && addr.port() == control_port {
            if addr.ip().is_loopback() {
                return true;
            }
            if let IpAddr::V4(v4) = addr.ip() {
                if local_overlay_ips.contains(&v4) {
                    return true;
                }
            }
            if !self.shared.cfg.loopback_only
                && crate::lan::interface_report()
                    .iter()
                    .any(|r| r.listen && r.ip == addr.ip())
            {
                return true;
            }
        }
        false
    }

    pub(super) async fn overlay_scan_step(
        &self,
        extra_peers: &[SocketAddr],
        last_present: &mut bool,
        last_peers: &mut Vec<std::net::Ipv4Addr>,
    ) -> (bool, bool) {
        let st = sidecar::discover(&self.shared.cfg.overlay).await;
        self.reconcile_listeners().await;
        self.overlay_scan_step_with_status(st, extra_peers, last_present, last_peers)
            .await
    }

    pub(super) async fn overlay_scan_step_with_status(
        &self,
        st: OverlayStatus,
        extra_peers: &[SocketAddr],
        last_present: &mut bool,
        last_peers: &mut Vec<std::net::Ipv4Addr>,
    ) -> (bool, bool) {
        const MAX_OVERLAY_PEER_CACHE: usize = 256;
        let present = st.present;
        {
            *self.shared.overlay.lock().expect("overlay") = st.clone();
        }
        let state_changed = present != *last_present || st.peers != *last_peers;
        if present != *last_present {
            *last_present = present;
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
        let port = self.control_port();
        let now = std::time::Instant::now();
        let mut probed_any = false;

        // 1. Explicit configured overlay targets (tests / static overrides):
        //    operator-supplied unicast targets honor armed pairing PINs and skip backoff.
        for &addr in extra_peers {
            if self.is_self_overlay_addr(addr, &st.local_ips) || self.already_live_on_ip(addr) {
                continue;
            }
            probed_any = true;
            if let Err(e) = self.dial(addr).await {
                debug!(%e, %addr, "overlay extra_peer dial");
            }
        }

        // Refresh live peers after Step 1 so newly connected extra_peers are
        // visible before Step 2 probes discovered mesh peers.
        let live = self.live_peers();
        let live_ips: Vec<IpAddr> = live.iter().map(|p| p.addr.ip()).collect();
        let live_ids: std::collections::HashSet<tetherly_core::DeviceId> =
            live.iter().map(|p| p.device_id.clone()).collect();

        // 2. Discovered EasyTier mesh peers: skip self, extra_peers already handled
        //    in Step 1, peers already live on LAN/Overlay, and back off non-Tetherly VPS nodes.
        for ip in &st.peers {
            if st.local_ips.contains(ip) || live_ips.contains(&IpAddr::V4(*ip)) {
                continue;
            }
            let addr = SocketAddr::from((*ip, port));
            if self.is_self_overlay_addr(addr, &st.local_ips)
                || extra_peers
                    .iter()
                    .any(|a| *a == addr || a.ip() == IpAddr::V4(*ip))
            {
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
                            .find(|(_, v)| matches!(v, super::OverlayPeerScanEntry::Backoff { .. }))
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
                            .find(|(_, v)| matches!(v, super::OverlayPeerScanEntry::Backoff { .. }))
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
        (state_changed, probed_any)
    }

    pub(super) async fn overlay_scan_loop(&self) {
        let mut stop = self.shared.shutdown.subscribe();
        let mut last_present = false;
        let mut last_peers: Vec<std::net::Ipv4Addr> = Vec::new();
        let extra_peers = self.shared.cfg.overlay.extra_peers.clone();
        loop {
            if *stop.borrow() {
                break;
            }
            let (state_changed, probed_any) = self
                .overlay_scan_step(&extra_peers, &mut last_present, &mut last_peers)
                .await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::path::PathBuf;

    #[tokio::test(flavor = "multi_thread")]
    async fn overlay_scan_skips_self_dial_when_extra_peers_includes_loopback() {
        let (node, dir, _clock) = crate::runtime::clipboard_policy_tests::temp_test_node_tweaked(
            "overlay-no-self-dial",
            1_000,
            |c| {
                c.overlay = crate::sidecar::OverlayConfig {
                    enabled: true,
                    cidrs: vec![("10.199.199.0".parse().unwrap(), 24)],
                    cli: PathBuf::from("tetherly-no-such-easytier-cli"),
                    rpc_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 1)),
                    extra_peers: Vec::new(),
                };
            },
        );
        node.spawn_listeners().await.unwrap();
        let self_v4 = node.control_addr();
        let self_v6 = SocketAddr::from((IpAddr::V6(Ipv6Addr::LOCALHOST), node.control_port()));
        let overlay_ip: Ipv4Addr = "10.199.199.10".parse().unwrap();
        let self_overlay = SocketAddr::from((overlay_ip, node.control_port()));
        let remote_peer = SocketAddr::from((
            "10.199.199.20".parse::<Ipv4Addr>().unwrap(),
            node.control_port(),
        ));

        assert!(node.is_self_overlay_addr(self_v4, &[]));
        assert!(node.is_self_overlay_addr(self_v6, &[]));
        assert!(node.is_self_overlay_addr(self_overlay, &[overlay_ip]));
        assert!(!node.is_self_overlay_addr(remote_peer, &[overlay_ip]));

        let mut last_present = false;
        let mut last_peers = Vec::new();
        let (_, probed_any) = node
            .overlay_scan_step(&[self_v4, self_v6], &mut last_present, &mut last_peers)
            .await;

        assert!(
            !probed_any,
            "overlay scan must not self-dial own loopback listeners in extra_peers"
        );
        assert!(node.live_peers().is_empty());
        assert_eq!(node.shared.telemetry.snapshot(0).handshakes_failed, 0);

        // When overlay local_ips includes `overlay_ip`, neither Step 1 extra_peers
        // nor Step 2 discovered peers self-dials `self_overlay`.
        let st_self_only = OverlayStatus {
            present: true,
            local_ips: vec![overlay_ip],
            peers: vec![overlay_ip],
            source: crate::sidecar::OverlaySource::Rpc,
        };
        let (_, probed_self_only) = node
            .overlay_scan_step_with_status(
                st_self_only,
                &[self_v4, self_v6, self_overlay],
                &mut last_present,
                &mut last_peers,
            )
            .await;
        assert!(
            !probed_self_only,
            "overlay scan must skip self loopback and own overlay local_ips in both Step 1 and Step 2"
        );

        // Even if discovered peers include our own overlay IP or an extra_peer
        // address already handled in Step 1, Step 2 skips them without probing.
        let st = OverlayStatus {
            present: true,
            local_ips: vec![overlay_ip],
            peers: vec![overlay_ip, "10.199.199.20".parse().unwrap()],
            source: crate::sidecar::OverlaySource::Rpc,
        };
        let (_, probed_step2) = node
            .overlay_scan_step_with_status(
                st,
                &[self_v4, remote_peer],
                &mut last_present,
                &mut last_peers,
            )
            .await;
        // `remote_peer` in extra_peers was attempted once in Step 1 (`probed_any == true`),
        // and Step 2 did NOT double-probe `10.199.199.20` (no backoff cache entry added).
        assert!(probed_step2);
        assert!(
            !node
                .shared
                .overlay_peer_cache
                .lock()
                .expect("overlay_peer_cache")
                .contains_key(&"10.199.199.20".parse().unwrap()),
            "Step 2 must exclude targets already handled in Step 1 extra_peers"
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
