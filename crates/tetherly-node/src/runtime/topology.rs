// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Topology layout, links and peers.

use super::*;
use crate::events::UiEvent;
use crate::store::{save_topology_layout, save_topology_policy, TopologyLayout, TopologyPolicy};
use std::collections::HashMap;
use tetherly_core::frame::InnerFrame;
use tetherly_core::{
    CoreError, DeviceId, DisplayEdge, DisplayRect, EdgeCrossingConfig, EdgeNeighbor,
    TopologyStateFrame, TopologySyncReqFrame, TopologyValidator,
};
use tracing::debug;

/// Status and configuration report for local spatial display topology.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TopologyLayoutReport {
    pub ok: bool,
    pub display: DisplayRect,
    /// `true` while `display` follows the OS (§221); `false` once pinned via
    /// `PATCH /topology/config {width|height|scale_factor}`.
    #[serde(default)]
    pub display_auto: bool,
    pub neighbors: HashMap<DisplayEdge, EdgeNeighbor>,
    pub config: EdgeCrossingConfig,
    pub peer_count: usize,
    pub message: String,
}

/// Summary entry for a peer's advertised display topology.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PeerTopologyItem {
    pub peer_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_alias: Option<String>,
    pub display: DisplayRect,
    pub neighbors: HashMap<DisplayEdge, EdgeNeighbor>,
    pub config: EdgeCrossingConfig,
    pub timestamp_ms: u64,
}

/// Report of all known remote peer display topologies.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TopologyPeersReport {
    pub ok: bool,
    pub count: usize,
    pub peers: Vec<PeerTopologyItem>,
    pub message: String,
}

/// Report returned when linking a peer to a display edge.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TopologyLinkReport {
    pub ok: bool,
    pub edge: DisplayEdge,
    pub peer_id: String,
    pub peer_edge: DisplayEdge,
    pub offset: i32,
    pub message: String,
}

/// Report returned when unlinking an edge neighbor.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TopologyUnlinkReport {
    pub ok: bool,
    pub edge: DisplayEdge,
    pub message: String,
}

/// Report returned when updating display geometry or crossing parameters.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TopologyConfigReport {
    pub ok: bool,
    pub display: DisplayRect,
    pub config: EdgeCrossingConfig,
    pub message: String,
}

/// Report returned after broadcasting topology synchronization.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TopologySyncReport {
    pub ok: bool,
    pub broadcast_count: usize,
    pub message: String,
}

/// Status and governance report for topology coordination policy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TopologyPolicyReport {
    pub ok: bool,
    pub policy: TopologyPolicy,
    pub message: String,
}

/// OS display probe used by the auto-display refresh (§221). Unit tests get
/// `None` so layout assertions stay deterministic across the macOS / Windows /
/// Linux CI runners (a headless runner would otherwise inject its own size).
pub(crate) fn probe_local_display() -> Option<(u32, u32, Option<f32>)> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        crate::platform::local_display_probe()
    }
}

/// Fold an OS probe into `layout.display` unless the user pinned it. Returns
/// `true` when the rectangle changed. A `None` scale keeps the stored scale.
pub(crate) fn apply_display_probe(
    layout: &mut TopologyLayout,
    probe: Option<(u32, u32, Option<f32>)>,
) -> bool {
    if layout.display_manual {
        return false;
    }
    let Some((w, h, scale)) = probe else {
        return false;
    };
    let next = DisplayRect::new(w, h, scale.unwrap_or(layout.display.scale_factor));
    if next == layout.display {
        return false;
    }
    layout.display = next;
    true
}

impl Node {
    /// Refresh the auto-tracked local display from the OS (§221). No-op when
    /// the display is pinned manually or the platform cannot report a size.
    pub fn topology_refresh_auto_display(&self) -> bool {
        let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
        apply_display_probe(&mut layout, probe_local_display())
    }

    /// Returns the current local spatial display topology, configured neighbors, and crossing settings.
    pub fn topology_layout(&self) -> TopologyLayoutReport {
        self.topology_refresh_auto_display();
        let layout = self
            .shared
            .topology_layout
            .lock()
            .expect("topology_layout")
            .clone();
        let peer_count = self
            .shared
            .peer_topologies
            .lock()
            .expect("peer_topologies")
            .len();
        TopologyLayoutReport {
            ok: true,
            display: layout.display,
            display_auto: !layout.display_manual,
            neighbors: layout.neighbors,
            config: layout.config,
            peer_count,
            message: "local topology layout".to_string(),
        }
    }

    /// Returns all known remote peer display topologies with aliases.
    pub fn topology_peers(&self) -> TopologyPeersReport {
        let map = self.shared.peer_topologies.lock().expect("peer_topologies");
        let live = self.live_peers();
        let mut peers = Vec::new();
        for (peer_id_str, frame) in map.iter() {
            let user_alias = DeviceId::parse(peer_id_str)
                .ok()
                .and_then(|did| self.peer_alias(&did))
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty() && a != peer_id_str);
            let alias = user_alias.or_else(|| {
                live.iter()
                    .find(|p| p.device_id.to_string() == *peer_id_str)
                    .map(|p| p.name.clone())
            });
            peers.push(PeerTopologyItem {
                peer_id: peer_id_str.clone(),
                peer_alias: alias,
                display: frame.display,
                neighbors: frame.neighbors.clone(),
                config: frame.config,
                timestamp_ms: frame.timestamp_ms,
            });
        }
        peers.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
        TopologyPeersReport {
            ok: true,
            count: peers.len(),
            peers,
            message: "known peer topologies".to_string(),
        }
    }

    /// Returns the current spatial topology coordination and inbound control policy.
    pub fn topology_policy(&self) -> TopologyPolicy {
        self.shared
            .topology_policy
            .lock()
            .expect("topology_policy")
            .clone()
    }

    /// Status and configuration report for topology policy.
    pub fn topology_policy_report(&self) -> TopologyPolicyReport {
        TopologyPolicyReport {
            ok: true,
            policy: self.topology_policy(),
            message: "topology policy report".to_string(),
        }
    }

    /// Update spatial topology coordination policy and persist to disk atomically with 0o600 permissions.
    pub fn set_topology_policy(
        &self,
        mut policy: TopologyPolicy,
    ) -> Result<TopologyPolicyReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        policy.sanitize();
        save_topology_policy(&self.shared.cfg.data_dir, &policy)
            .map_err(|e| CoreError::File(format!("failed to save topology_policy.json: {e}")))?;
        *self.shared.topology_policy.lock().expect("topology_policy") = policy.clone();

        self.emit(UiEvent::topology_policy_changed(
            policy.enabled,
            policy.allow_inbound_control,
            policy.auto_link_paired_peers,
            policy.allowed_groups.clone(),
            policy.allowed_tags.clone(),
            policy
                .allowed_types
                .iter()
                .map(|t| t.as_str().to_string())
                .collect(),
            now,
        ));

        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "topology_policy_changed",
            None::<String>,
            format!(
                "Updated topology policy: enabled={}, allow_inbound_control={}, auto_link_paired_peers={}, groups={:?}, tags={:?}, types={:?}",
                policy.enabled,
                policy.allow_inbound_control,
                policy.auto_link_paired_peers,
                policy.allowed_groups,
                policy.allowed_tags,
                policy.allowed_types,
            ),
            true,
        );

        Ok(TopologyPolicyReport {
            ok: true,
            policy,
            message: "topology policy updated successfully".to_string(),
        })
    }

    /// Links a remote peer's display edge to the specified local edge.
    pub async fn topology_link_neighbor(
        &self,
        edge: DisplayEdge,
        peer_target: &str,
        peer_edge: Option<DisplayEdge>,
        offset: Option<i32>,
    ) -> Result<TopologyLinkReport, CoreError> {
        let peer_id = self.resolve_peer(peer_target)?;
        let peer_str = peer_id.to_string();
        let target_edge = peer_edge.unwrap_or_else(|| edge.opposite());
        let target_offset = offset.unwrap_or(0).clamp(-4096, 4096);

        let now = self.shared.clock.unix_ms();
        let neighbor = EdgeNeighbor {
            peer_id: peer_str.clone(),
            peer_edge: target_edge,
            offset: target_offset,
        };

        let neighbors_count = {
            let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
            // Keep 1-to-1 peer-edge uniqueness so dragging a screen across edges never leaves
            // stale duplicate edges for the same peer in `layout.neighbors`.
            layout
                .neighbors
                .retain(|k, v| *k == edge || v.peer_id != peer_str);
            layout.neighbors.insert(edge, neighbor);
            save_topology_layout(&self.shared.cfg.data_dir, &layout).map_err(|e| {
                CoreError::File(format!("failed to save topology_layout.json: {e}"))
            })?;
            layout.neighbors.len()
        };

        let policy = self.topology_policy();
        self.emit(UiEvent::topology_changed(
            policy.enabled,
            neighbors_count,
            now,
        ));

        let alias = self
            .peer_alias(&peer_id)
            .unwrap_or_else(|| peer_str.clone());
        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "topology_neighbor_linked",
            Some(peer_str.clone()),
            format!(
                "Linked local edge {:?} to peer {} ({}) edge {:?} with offset {}",
                edge, alias, peer_str, target_edge, target_offset
            ),
            true,
        );

        // Broadcast updated state in the background
        let node = self.clone_handle();
        tokio::spawn(async move {
            let _ = node.topology_broadcast_state().await;
        });

        Ok(TopologyLinkReport {
            ok: true,
            edge,
            peer_id: peer_str,
            peer_edge: target_edge,
            offset: target_offset,
            message: format!("neighbor linked at {:?}", edge),
        })
    }

    /// Unlinks any peer attached to the specified local display edge.
    pub async fn topology_unlink_neighbor(
        &self,
        edge: DisplayEdge,
    ) -> Result<TopologyUnlinkReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        let (removed, neighbors_count) = {
            let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
            let removed = layout.neighbors.remove(&edge);
            save_topology_layout(&self.shared.cfg.data_dir, &layout).map_err(|e| {
                CoreError::File(format!("failed to save topology_layout.json: {e}"))
            })?;
            (removed, layout.neighbors.len())
        };

        let policy = self.topology_policy();
        self.emit(UiEvent::topology_changed(
            policy.enabled,
            neighbors_count,
            now,
        ));

        let removed_peer = removed.as_ref().map(|n| n.peer_id.clone());
        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "topology_neighbor_unlinked",
            removed_peer,
            format!("Unlinked neighbor from local edge {:?}", edge),
            true,
        );

        // Broadcast updated state in the background
        let node = self.clone_handle();
        tokio::spawn(async move {
            let _ = node.topology_broadcast_state().await;
        });

        Ok(TopologyUnlinkReport {
            ok: true,
            edge,
            message: format!("neighbor unlinked from {:?}", edge),
        })
    }

    /// Updates display geometry and edge crossing parameters.
    #[allow(clippy::too_many_arguments)]
    pub async fn topology_update_config(
        &self,
        resistance_px: Option<u32>,
        delay_ms: Option<u32>,
        corner_lock_size_px: Option<u32>,
        wrap_around: Option<bool>,
        width: Option<u32>,
        height: Option<u32>,
        scale_factor: Option<f32>,
        redundancy_band_px: Option<u32>,
        slow_dwell_ms: Option<u32>,
        fast_push_delta_px: Option<u32>,
        entry_return_grace_ms: Option<u32>,
        remote_speed_percent: Option<u32>,
        display_auto: Option<bool>,
    ) -> Result<TopologyConfigReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        let (display, config, neighbors_count) = {
            let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
            // §221: `display_auto: true` drops the manual pin and re-reads the
            // OS right away; explicit geometry below pins it again.
            if display_auto == Some(true) {
                layout.display_manual = false;
                apply_display_probe(&mut layout, probe_local_display());
            }
            if width.is_some() || height.is_some() || scale_factor.is_some() {
                layout.display_manual = true;
            }
            if let Some(res) = resistance_px {
                layout.config.resistance_px = TopologyValidator::clamp_resistance(res);
            }
            if let Some(del) = delay_ms {
                layout.config.delay_ms = TopologyValidator::clamp_delay(del);
            }
            if let Some(cls) = corner_lock_size_px {
                layout.config.corner_lock_size_px = TopologyValidator::clamp_corner_lock(cls);
            }
            if let Some(wrap) = wrap_around {
                layout.config.wrap_around = wrap;
            }
            if let Some(band) = redundancy_band_px {
                layout.config.redundancy_band_px = TopologyValidator::clamp_redundancy_band(band);
            }
            if let Some(dwell) = slow_dwell_ms {
                layout.config.slow_dwell_ms = TopologyValidator::clamp_slow_dwell(dwell);
            }
            if let Some(fpd) = fast_push_delta_px {
                layout.config.fast_push_delta_px = TopologyValidator::clamp_fast_push_delta(fpd);
            }
            if let Some(grace) = entry_return_grace_ms {
                layout.config.entry_return_grace_ms =
                    TopologyValidator::clamp_entry_return_grace(grace);
            }
            if let Some(speed) = remote_speed_percent {
                layout.config.remote_speed_percent =
                    TopologyValidator::clamp_remote_speed_percent(speed);
            }
            if let Some(w) = width {
                layout.display.width = TopologyValidator::clamp_width(w);
            }
            if let Some(h) = height {
                layout.display.height = TopologyValidator::clamp_height(h);
            }
            if let Some(scale) = scale_factor {
                layout.display.scale_factor = TopologyValidator::clamp_scale(scale);
            }
            save_topology_layout(&self.shared.cfg.data_dir, &layout).map_err(|e| {
                CoreError::File(format!("failed to save topology_layout.json: {e}"))
            })?;
            (layout.display, layout.config, layout.neighbors.len())
        };

        let policy = self.topology_policy();
        self.emit(UiEvent::topology_changed(
            policy.enabled,
            neighbors_count,
            now,
        ));

        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "topology_config_updated",
            None::<String>,
            format!(
                "Updated topology config: display={}x{}@{:.2}, resistance={}px, delay={}ms, corner_lock={}px, wrap={}, band={}px, slow_dwell={}ms, fast_push={}px, entry_return_grace={}ms, remote_speed={}%",
                display.width, display.height, display.scale_factor,
                config.resistance_px, config.delay_ms, config.corner_lock_size_px, config.wrap_around,
                config.redundancy_band_px, config.slow_dwell_ms, config.fast_push_delta_px,
                config.entry_return_grace_ms, config.remote_speed_percent
            ),
            true,
        );

        // Broadcast updated state in the background
        let node = self.clone_handle();
        tokio::spawn(async move {
            let _ = node.topology_broadcast_state().await;
        });

        Ok(TopologyConfigReport {
            ok: true,
            display,
            config,
            message: "topology configuration updated".to_string(),
        })
    }

    /// Broadcast current spatial display topology to all connected and eligible peers.
    pub async fn topology_broadcast_state(&self) -> Result<usize, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        let my_id = self.shared.identity.device_id().to_string();
        self.topology_refresh_auto_display();
        let (display, neighbors, config) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            (layout.display, layout.neighbors.clone(), layout.config)
        };

        let frame = TopologyStateFrame {
            device_id: my_id,
            display,
            neighbors,
            config,
            timestamp_ms: now_ms,
        };

        let inner = frame.to_frame()?;
        let live = self.live_peers();
        let policy = self.topology_policy();
        let mut broadcast_count = 0;

        for p in live {
            let profile = self.peer_profile(&p.device_id);
            if policy.is_peer_eligible(&profile)
                && self.send_to(&p.device_id, inner.clone()).await.is_ok()
            {
                broadcast_count += 1;
            }
        }

        Ok(broadcast_count)
    }

    /// Request topology state synchronization from all eligible connected peers.
    pub async fn topology_request_sync(&self) -> Result<usize, CoreError> {
        let now_ms = self.shared.clock.unix_ms();
        let req_frame = TopologySyncReqFrame {
            request_id: format!("topo_req_{}", now_ms),
            timestamp_ms: now_ms,
        };
        let inner = req_frame.to_frame()?;
        let live = self.live_peers();
        let policy = self.topology_policy();
        let mut sent = 0;

        for p in live {
            let profile = self.peer_profile(&p.device_id);
            if policy.is_peer_eligible(&profile)
                && self.send_to(&p.device_id, inner.clone()).await.is_ok()
            {
                sent += 1;
            }
        }

        Ok(sent)
    }

    /// Build a `TopologyStateFrame` to send on session attach when this node
    /// has spatial neighbor links configured and the peer is eligible. Keeps
    /// bare nodes (and unit tests with empty topology) wire-quiet on attach
    /// while ensuring configured topologies sync automatically on connect.
    pub(crate) fn initial_topology_frame_for_peer(&self, peer: &DeviceId) -> Option<InnerFrame> {
        let policy = self.topology_policy();
        let profile = self.peer_profile(peer);
        if !policy.enabled || !policy.is_peer_eligible(&profile) {
            return None;
        }
        self.topology_refresh_auto_display();
        let (display, neighbors, config) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            if layout.neighbors.is_empty() {
                return None;
            }
            (layout.display, layout.neighbors.clone(), layout.config)
        };
        let frame = TopologyStateFrame {
            device_id: self.shared.identity.device_id().to_string(),
            display,
            neighbors,
            config,
            timestamp_ms: self.shared.clock.unix_ms(),
        };
        frame.to_frame().ok()
    }

    /// Ingest and process an inbound TopologyStateFrame from a connected peer.
    pub fn receive_topology_state(&self, peer: &DeviceId, mut frame: TopologyStateFrame) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_alias(peer).unwrap_or_else(|| peer_str.clone());

        let policy = self.topology_policy();
        let profile = self.peer_profile(peer);

        if !policy.enabled || !policy.is_peer_eligible(&profile) {
            debug!(peer = %peer, "topology state ignored: policy disabled or peer not eligible");
            return;
        }

        frame.sanitize();
        frame.device_id = peer_str.clone();

        let width = frame.display.width;
        let height = frame.display.height;
        let scale_factor = frame.display.scale_factor;

        let my_id = self.shared.identity.device_id().to_string();
        let reciprocal = if policy.auto_link_paired_peers && self.is_trusted(peer) {
            [
                DisplayEdge::Top,
                DisplayEdge::Bottom,
                DisplayEdge::Left,
                DisplayEdge::Right,
            ]
            .into_iter()
            .find_map(|peer_edge| {
                frame
                    .neighbors
                    .get(&peer_edge)
                    .filter(|n| n.peer_id == my_id)
                    .map(|n| {
                        (
                            n.peer_edge,
                            EdgeNeighbor {
                                peer_id: peer_str.clone(),
                                peer_edge,
                                offset: (-n.offset).clamp(-4096, 4096),
                            },
                        )
                    })
            })
        } else {
            None
        };

        let peer_previously_linked_me = {
            let mut cache = self.shared.peer_topologies.lock().expect("peer_topologies");
            let prev = cache
                .get(&peer_str)
                .is_some_and(|old| old.neighbors.values().any(|n| n.peer_id == my_id));
            cache.insert(peer_str.clone(), frame);
            prev
        };

        if let Some((my_edge, neighbor)) = reciprocal {
            let (changed, neighbors_count, should_reply) = {
                let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
                let prev_len = layout.neighbors.len();
                layout
                    .neighbors
                    .retain(|k, v| *k == my_edge || v.peer_id != peer_str);
                let removed_stale = layout.neighbors.len() != prev_len;
                let edge_updated = match layout.neighbors.get(&my_edge) {
                    None => {
                        layout.neighbors.insert(my_edge, neighbor.clone());
                        true
                    }
                    Some(existing) if existing.peer_id == peer_str => {
                        if existing != &neighbor {
                            layout.neighbors.insert(my_edge, neighbor.clone());
                            true
                        } else {
                            false
                        }
                    }
                    Some(_) => false,
                };
                if removed_stale || edge_updated {
                    let _ = save_topology_layout(&self.shared.cfg.data_dir, &layout);
                    (true, layout.neighbors.len(), edge_updated)
                } else {
                    (false, layout.neighbors.len(), false)
                }
            };
            if changed {
                self.emit(UiEvent::topology_changed(
                    policy.enabled,
                    neighbors_count,
                    now_ms,
                ));
                self.record_audit(
                    AuditCategory::Config,
                    AuditSeverity::Info,
                    "topology_neighbor_auto_linked",
                    Some(peer_str.clone()),
                    format!(
                        "Auto-linked reciprocal local edge {:?} -> peer {} ({}) edge {:?} offset {}",
                        my_edge, alias, peer_str, neighbor.peer_edge, neighbor.offset
                    ),
                    true,
                );
                if should_reply {
                    // Reply once with our own display & updated neighbor table so
                    // the peer learns our resolution/scale immediately too.
                    let node = self.clone_handle();
                    let target = peer.clone();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            if let Some(reply) = node.initial_topology_frame_for_peer(&target) {
                                let _ = node.send_to(&target, reply).await;
                            }
                        });
                    }
                }
            }
        } else if peer_previously_linked_me
            && policy.auto_link_paired_peers
            && self.is_trusted(peer)
        {
            let removed_count = {
                let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
                let prev_len = layout.neighbors.len();
                layout.neighbors.retain(|_, v| v.peer_id != peer_str);
                if layout.neighbors.len() != prev_len {
                    let _ = save_topology_layout(&self.shared.cfg.data_dir, &layout);
                    Some(layout.neighbors.len())
                } else {
                    None
                }
            };
            if let Some(neighbors_count) = removed_count {
                self.emit(UiEvent::topology_changed(
                    policy.enabled,
                    neighbors_count,
                    now_ms,
                ));
                self.record_audit(
                    AuditCategory::Config,
                    AuditSeverity::Info,
                    "topology_neighbor_auto_unlinked",
                    Some(peer_str.clone()),
                    format!(
                        "Removed stale reciprocal edge(s) for peer {} ({}) after peer unlinked",
                        alias, peer_str
                    ),
                    true,
                );
            }
        }

        self.emit(UiEvent::peer_topology_updated(
            &peer_str,
            &alias,
            width,
            height,
            scale_factor,
            now_ms,
        ));

        self.record_audit(
            AuditCategory::Config,
            AuditSeverity::Info,
            "peer_topology_updated",
            Some(peer_str),
            format!(
                "Updated topology for peer {} ({}): display={}x{}",
                alias, peer, width, height
            ),
            true,
        );
    }

    /// Ingest and process an inbound TopologySyncReqFrame from a connected peer.
    pub fn receive_topology_sync_req(&self, peer: &DeviceId, _frame: TopologySyncReqFrame) {
        let policy = self.topology_policy();
        let profile = self.peer_profile(peer);

        if !policy.enabled || !policy.is_peer_eligible(&profile) {
            return;
        }

        let my_id = self.shared.identity.device_id().to_string();
        let now_ms = self.shared.clock.unix_ms();
        let (display, neighbors, config) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            (layout.display, layout.neighbors.clone(), layout.config)
        };

        let frame = TopologyStateFrame {
            device_id: my_id,
            display,
            neighbors,
            config,
            timestamp_ms: now_ms,
        };

        let node = self.clone_handle();
        let target = peer.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Ok(inner) = frame.to_frame() {
                    let _ = node.send_to(&target, inner).await;
                }
            });
        }
    }
}

#[cfg(test)]
mod auto_display_tests {
    use super::{apply_display_probe, TopologyLayout};
    use tetherly_core::DisplayRect;

    fn layout(manual: bool) -> TopologyLayout {
        TopologyLayout {
            display_manual: manual,
            ..TopologyLayout::default()
        }
    }

    #[test]
    fn probe_replaces_the_default_rectangle_and_keeps_scale_when_unknown() {
        let mut l = layout(false);
        assert!(apply_display_probe(&mut l, Some((1470, 956, None))));
        assert_eq!(l.display, DisplayRect::new(1470, 956, 1.0));
        assert!(!l.display_manual, "auto refresh never pins the display");
    }

    #[test]
    fn probe_scale_is_adopted_and_clamped() {
        let mut l = layout(false);
        assert!(apply_display_probe(&mut l, Some((1470, 956, Some(2.0)))));
        assert_eq!(l.display.scale_factor, 2.0);
        // 16-bit garbage from a broken driver is clamped, not trusted verbatim.
        assert!(apply_display_probe(&mut l, Some((65535, 1, Some(9.0)))));
        assert_eq!(l.display, DisplayRect::new(15360, 240, 4.0));
    }

    #[test]
    fn manual_pin_and_missing_probe_leave_the_rectangle_alone() {
        let mut pinned = layout(true);
        pinned.display = DisplayRect::new(2560, 1440, 1.25);
        assert!(!apply_display_probe(
            &mut pinned,
            Some((1470, 956, Some(2.0)))
        ));
        assert_eq!(pinned.display, DisplayRect::new(2560, 1440, 1.25));

        let mut auto = layout(false);
        assert!(!apply_display_probe(&mut auto, None));
        assert_eq!(auto.display, DisplayRect::default());
    }

    #[test]
    fn unchanged_probe_reports_no_change() {
        let mut l = layout(false);
        assert!(!apply_display_probe(&mut l, Some((1920, 1080, Some(1.0)))));
        assert!(!apply_display_probe(&mut l, Some((1920, 1080, None))));
    }

    #[tokio::test]
    async fn receive_topology_state_auto_links_reciprocal_edge_for_trusted_peer() {
        use tetherly_core::{
            DisplayEdge, EdgeCrossingConfig, EdgeNeighbor, TopologyStateFrame, TrustStore,
        };
        let (laptop, dir_laptop) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-reciprocal-laptop");
        let (desktop, dir_desktop) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-reciprocal-desktop");

        let desktop_id = desktop.identity().device_id();
        let laptop_id = laptop.identity().device_id();
        laptop
            .shared
            .trust
            .lock()
            .unwrap()
            .put(tetherly_core::TrustedPeer {
                device_id: desktop_id.clone(),
                alias: "home-win".into(),
                id_pk: *desktop.identity().id_pk(),
                n_pk: *desktop.identity().n_pk(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();

        // Desktop places Laptop on its Right edge (`peer_edge = Left`, `offset = 120`).
        let mut neighbors = std::collections::HashMap::new();
        neighbors.insert(
            DisplayEdge::Right,
            EdgeNeighbor {
                peer_id: laptop_id.to_string(),
                peer_edge: DisplayEdge::Left,
                offset: 120,
            },
        );
        laptop.receive_topology_state(
            desktop_id,
            TopologyStateFrame {
                device_id: desktop_id.to_string(),
                display: DisplayRect::new(1920, 1080, 1.0),
                neighbors,
                config: EdgeCrossingConfig::default(),
                timestamp_ms: 100,
            },
        );

        let report = laptop.topology_layout();
        let left = report
            .neighbors
            .get(&DisplayEdge::Left)
            .expect("reciprocal Left edge must be auto-linked on laptop");
        assert_eq!(left.peer_id, desktop_id.to_string());
        assert_eq!(left.peer_edge, DisplayEdge::Right);
        assert_eq!(left.offset, -120);

        laptop.shutdown();
        desktop.shutdown();
        let _ = std::fs::remove_dir_all(dir_laptop);
        let _ = std::fs::remove_dir_all(dir_desktop);
    }

    #[tokio::test]
    async fn topology_link_neighbor_deduplicates_previous_edge_for_same_peer() {
        use tetherly_core::{DisplayEdge, TrustStore};
        let (mac, dir_mac) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-dedup-mac");
        let (win, dir_win) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-dedup-win");

        let win_id = win.identity().device_id();
        mac.shared
            .trust
            .lock()
            .unwrap()
            .put(tetherly_core::TrustedPeer {
                device_id: win_id.clone(),
                alias: "home-win".into(),
                id_pk: *win.identity().id_pk(),
                n_pk: *win.identity().n_pk(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();

        mac.topology_link_neighbor(
            DisplayEdge::Right,
            win_id.as_str(),
            Some(DisplayEdge::Left),
            Some(-201),
        )
        .await
        .unwrap();
        mac.topology_link_neighbor(
            DisplayEdge::Top,
            win_id.as_str(),
            Some(DisplayEdge::Bottom),
            Some(54),
        )
        .await
        .unwrap();

        let report = mac.topology_layout();
        assert_eq!(report.neighbors.len(), 1);
        assert!(!report.neighbors.contains_key(&DisplayEdge::Right));
        let top = report
            .neighbors
            .get(&DisplayEdge::Top)
            .expect("Top edge present");
        assert_eq!(top.peer_id, win_id.to_string());
        assert_eq!(top.peer_edge, DisplayEdge::Bottom);
        assert_eq!(top.offset, 54);

        mac.shutdown();
        win.shutdown();
        let _ = std::fs::remove_dir_all(dir_mac);
        let _ = std::fs::remove_dir_all(dir_win);
    }

    #[tokio::test]
    async fn receive_topology_state_moves_updates_and_unlinks_reciprocal_edge_without_duplicates() {
        use tetherly_core::{
            DisplayEdge, EdgeCrossingConfig, EdgeNeighbor, TopologyStateFrame, TrustStore,
        };
        let (win, dir_win) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-sync-win");
        let (mac, dir_mac) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-sync-mac");

        let mac_id = mac.identity().device_id();
        let win_id = win.identity().device_id();
        win.shared
            .trust
            .lock()
            .unwrap()
            .put(tetherly_core::TrustedPeer {
                device_id: mac_id.clone(),
                alias: "mac-local".into(),
                id_pk: *mac.identity().id_pk(),
                n_pk: *mac.identity().n_pk(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();

        // 1) Mac places Win on Mac's Right (`peer_edge = Left, offset = 120`) -> Win gets Left (-120).
        let mut n1 = std::collections::HashMap::new();
        n1.insert(
            DisplayEdge::Right,
            EdgeNeighbor {
                peer_id: win_id.to_string(),
                peer_edge: DisplayEdge::Left,
                offset: 120,
            },
        );
        win.receive_topology_state(
            mac_id,
            TopologyStateFrame {
                device_id: mac_id.to_string(),
                display: DisplayRect::new(1470, 956, 1.0),
                neighbors: n1,
                config: EdgeCrossingConfig::default(),
                timestamp_ms: 100,
            },
        );
        assert_eq!(win.topology_layout().neighbors.len(), 1);
        assert_eq!(
            win.topology_layout()
                .neighbors
                .get(&DisplayEdge::Left)
                .map(|n| (n.peer_edge, n.offset)),
            Some((DisplayEdge::Right, -120))
        );

        // 2) Mac moves Win to Mac's Top (`peer_edge = Bottom, offset = 64`) -> Win drops stale Left and sets Bottom (-64).
        let mut n2 = std::collections::HashMap::new();
        n2.insert(
            DisplayEdge::Top,
            EdgeNeighbor {
                peer_id: win_id.to_string(),
                peer_edge: DisplayEdge::Bottom,
                offset: 64,
            },
        );
        win.receive_topology_state(
            mac_id,
            TopologyStateFrame {
                device_id: mac_id.to_string(),
                display: DisplayRect::new(1470, 956, 1.0),
                neighbors: n2,
                config: EdgeCrossingConfig::default(),
                timestamp_ms: 200,
            },
        );
        let rep2 = win.topology_layout();
        assert_eq!(rep2.neighbors.len(), 1);
        assert!(!rep2.neighbors.contains_key(&DisplayEdge::Left));
        assert_eq!(
            rep2.neighbors
                .get(&DisplayEdge::Bottom)
                .map(|n| (n.peer_edge, n.offset)),
            Some((DisplayEdge::Top, -64))
        );

        // 3) Mac unlinks Win (empty neighbors) -> Win removes stale Bottom edge cleanly.
        win.receive_topology_state(
            mac_id,
            TopologyStateFrame {
                device_id: mac_id.to_string(),
                display: DisplayRect::new(1470, 956, 1.0),
                neighbors: std::collections::HashMap::new(),
                config: EdgeCrossingConfig::default(),
                timestamp_ms: 300,
            },
        );
        assert!(win.topology_layout().neighbors.is_empty());

        win.shutdown();
        mac.shutdown();
        let _ = std::fs::remove_dir_all(dir_win);
        let _ = std::fs::remove_dir_all(dir_mac);
    }
}
