// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Topology layout, links and peers.

use super::*;
use crate::events::UiEvent;
use crate::store::{save_topology_layout, save_topology_policy, TopologyLayout, TopologyPolicy};
use std::collections::HashMap;
use tetherly_core::frame::InnerFrame;
use tetherly_core::topology::PeerEdgeVersion;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    pub message: String,
}

/// Report returned after atomically replacing the full display neighbor layout.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TopologyLayoutPutResult {
    pub ok: bool,
    pub neighbors_count: usize,
    pub conflicts: Vec<String>,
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
    layout.revision = layout.revision.saturating_add(1);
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
        let mut peers = Vec::new();
        for (peer_id_str, frame) in map.iter() {
            let alias = DeviceId::parse(peer_id_str)
                .ok()
                .map(|did| self.peer_display_name(&did))
                .filter(|name| name != peer_id_str);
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
        self.shared
            .topology_policy_enabled
            .store(policy.enabled, std::sync::atomic::Ordering::Release);

        if !policy.enabled && self.input_engine_seat() == tetherly_core::CursorSeat::Remote {
            let (cx, cy) = self.rescue_seat_to_local(false);
            crate::platform::warp_mouse_position(cx, cy);
        }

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

    fn peer_seen_lamports(
        peer_topos: &HashMap<String, TopologyStateFrame>,
        my_id: &str,
    ) -> HashMap<String, u64> {
        peer_topos
            .iter()
            .filter_map(|(peer_id, frame)| {
                frame
                    .edge_versions
                    .get(my_id)
                    .map(|v| (peer_id.clone(), v.lamport))
            })
            .collect()
    }

    fn detect_peer_conflict(
        &self,
        peer_str: &str,
        target_edge: DisplayEdge,
        my_id: &str,
        peer_topos: &HashMap<String, TopologyStateFrame>,
    ) -> Option<String> {
        let pt = peer_topos.get(peer_str)?;
        let existing = pt.neighbors.get(&target_edge)?;
        if existing.peer_id == my_id {
            return None;
        }
        let peer_label = DeviceId::parse(peer_str)
            .ok()
            .map(|d| self.peer_display_name(&d))
            .unwrap_or_else(|| peer_str.to_string());
        let third_label = DeviceId::parse(&existing.peer_id)
            .ok()
            .map(|d| self.peer_display_name(&d))
            .unwrap_or_else(|| existing.peer_id.clone());
        Some(format!(
            "peer {} edge {:?} is already linked to {}",
            peer_label, target_edge, third_label
        ))
    }

    fn bump_edge_version(
        layout: &mut TopologyLayout,
        peer_str: &str,
        my_id: &str,
        peer_seen: &HashMap<String, u64>,
        linked: bool,
    ) {
        let local_l = layout
            .edge_versions
            .get(peer_str)
            .map(|v| v.lamport)
            .unwrap_or(0);
        let remote_l = peer_seen.get(peer_str).copied().unwrap_or(0);
        let lamport = local_l.max(remote_l).saturating_add(1);
        layout.edge_versions.insert(
            peer_str.to_string(),
            PeerEdgeVersion {
                lamport,
                writer_id: my_id.to_string(),
                linked,
            },
        );
    }

    fn suppress_legacy_unlink(&self, peer_str: &str) {
        self.shared
            .topology_unlink_suppress
            .lock()
            .expect("topology_unlink_suppress")
            .insert(
                peer_str.to_string(),
                std::time::Instant::now() + std::time::Duration::from_secs(5),
            );
    }

    fn clear_legacy_unlink_suppress(&self, peer_str: &str) {
        self.shared
            .topology_unlink_suppress
            .lock()
            .expect("topology_unlink_suppress")
            .remove(peer_str);
    }

    /// Links a remote peer's display edge to the specified local edge.
    pub async fn topology_link_neighbor(
        &self,
        edge: DisplayEdge,
        peer_target: &str,
        peer_edge: Option<DisplayEdge>,
        offset: Option<i32>,
    ) -> Result<TopologyLinkReport, CoreError> {
        self.topology_link_neighbor_with_options(edge, peer_target, peer_edge, offset, false)
            .await
    }

    fn resolve_link_peer(&self, peer_target: &str) -> Result<DeviceId, CoreError> {
        let my_id = self.shared.identity.device_id();
        if peer_target.trim() == my_id.as_str() {
            return Err(CoreError::InvalidPayload(
                "cannot link local device to itself".to_string(),
            ));
        }
        let peer_id = self.resolve_peer(peer_target)?;
        if &peer_id == my_id {
            return Err(CoreError::InvalidPayload(
                "cannot link local device to itself".to_string(),
            ));
        }
        Ok(peer_id)
    }

    /// Links a remote peer's display edge to the specified local edge, optionally
    /// replacing all other edges atomically in one CRDT revision.
    pub async fn topology_link_neighbor_with_options(
        &self,
        edge: DisplayEdge,
        peer_target: &str,
        peer_edge: Option<DisplayEdge>,
        offset: Option<i32>,
        replace_other_edges: bool,
    ) -> Result<TopologyLinkReport, CoreError> {
        let peer_id = self.resolve_link_peer(peer_target)?;
        let peer_str = peer_id.to_string();
        let my_id = self.shared.identity.device_id().to_string();
        let target_edge = peer_edge.unwrap_or_else(|| edge.opposite());
        let target_offset = offset
            .unwrap_or(0)
            .clamp(TopologyValidator::MIN_OFFSET, TopologyValidator::MAX_OFFSET);

        let now = self.shared.clock.unix_ms();
        let neighbor = EdgeNeighbor {
            peer_id: peer_str.clone(),
            peer_edge: target_edge,
            offset: target_offset,
        };

        let peer_topos = self
            .shared
            .peer_topologies
            .lock()
            .expect("peer_topologies")
            .clone();
        let peer_seen = Self::peer_seen_lamports(&peer_topos, &my_id);
        let conflict = self.detect_peer_conflict(&peer_str, target_edge, &my_id, &peer_topos);

        let (neighbors_count, unlinked_peers) = {
            let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
            let mut unlinked = Vec::new();
            if replace_other_edges {
                for n in layout.neighbors.values() {
                    if n.peer_id != peer_str && !unlinked.contains(&n.peer_id) {
                        unlinked.push(n.peer_id.clone());
                    }
                }
                layout.neighbors.clear();
            } else {
                if let Some(prev) = layout.neighbors.get(&edge) {
                    if prev.peer_id != peer_str
                        && !layout
                            .neighbors
                            .iter()
                            .any(|(k, v)| *k != edge && v.peer_id == prev.peer_id)
                    {
                        unlinked.push(prev.peer_id.clone());
                    }
                }
                // Keep 1-to-1 peer-edge uniqueness so dragging a screen across edges never leaves
                // stale duplicate edges for the same peer in `layout.neighbors`.
                layout
                    .neighbors
                    .retain(|k, v| *k == edge || v.peer_id != peer_str);
            }
            layout.neighbors.insert(edge, neighbor);
            for old_peer in &unlinked {
                Self::bump_edge_version(&mut layout, old_peer, &my_id, &peer_seen, false);
            }
            Self::bump_edge_version(&mut layout, &peer_str, &my_id, &peer_seen, true);
            layout.revision = layout.revision.saturating_add(1);
            save_topology_layout(&self.shared.cfg.data_dir, &layout).map_err(|e| {
                CoreError::File(format!("failed to save topology_layout.json: {e}"))
            })?;
            (layout.neighbors.len(), unlinked)
        };

        self.clear_legacy_unlink_suppress(&peer_str);
        for old_peer in &unlinked_peers {
            self.suppress_legacy_unlink(old_peer);
        }

        let policy = self.topology_policy();
        self.emit(UiEvent::topology_changed(
            policy.enabled,
            neighbors_count,
            now,
        ));

        let alias = self.peer_display_name(&peer_id);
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
            conflict,
            message: format!("neighbor linked at {:?}", edge),
        })
    }

    /// Atomically replaces the full local neighbor layout in a single CRDT revision,
    /// tombstoning any removed peers, persisting once, and broadcasting once.
    pub async fn topology_replace_neighbors(
        &self,
        specs: Vec<(DisplayEdge, String, Option<DisplayEdge>, Option<i32>)>,
    ) -> Result<TopologyLayoutPutResult, CoreError> {
        let my_id_obj = self.shared.identity.device_id();
        let my_id = my_id_obj.to_string();
        let mut seen_edges = std::collections::HashSet::new();
        let mut seen_peers = std::collections::HashSet::new();
        let mut resolved = Vec::with_capacity(specs.len());

        for (edge, peer_target, peer_edge, offset) in specs {
            if !seen_edges.insert(edge) {
                return Err(CoreError::InvalidPayload(format!(
                    "duplicate local edge {:?} in layout",
                    edge
                )));
            }
            let peer_id = self.resolve_link_peer(&peer_target)?;
            let peer_str = peer_id.to_string();
            if !seen_peers.insert(peer_str.clone()) {
                return Err(CoreError::InvalidPayload(format!(
                    "duplicate peer {} in layout",
                    peer_str
                )));
            }
            let target_edge = peer_edge.unwrap_or_else(|| edge.opposite());
            let target_offset = offset
                .unwrap_or(0)
                .clamp(TopologyValidator::MIN_OFFSET, TopologyValidator::MAX_OFFSET);
            resolved.push((
                edge,
                EdgeNeighbor {
                    peer_id: peer_str,
                    peer_edge: target_edge,
                    offset: target_offset,
                },
            ));
        }

        let peer_topos = self
            .shared
            .peer_topologies
            .lock()
            .expect("peer_topologies")
            .clone();
        let peer_seen = Self::peer_seen_lamports(&peer_topos, &my_id);
        let mut conflicts = Vec::new();
        for (_, n) in &resolved {
            if let Some(c) = self.detect_peer_conflict(&n.peer_id, n.peer_edge, &my_id, &peer_topos)
            {
                conflicts.push(c);
            }
        }

        let next_neighbors: HashMap<DisplayEdge, EdgeNeighbor> = resolved.into_iter().collect();
        let now = self.shared.clock.unix_ms();

        let (neighbors_count, changed, linked_peers, unlinked_peers) = {
            let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
            let mut prev_by_peer: HashMap<String, (DisplayEdge, EdgeNeighbor)> = HashMap::new();
            for (e, n) in &layout.neighbors {
                prev_by_peer.insert(n.peer_id.clone(), (*e, n.clone()));
            }
            let mut next_by_peer: HashMap<String, (DisplayEdge, EdgeNeighbor)> = HashMap::new();
            for (e, n) in &next_neighbors {
                next_by_peer.insert(n.peer_id.clone(), (*e, n.clone()));
            }

            let mut unlinked = Vec::new();
            for old_peer in prev_by_peer.keys() {
                if !next_by_peer.contains_key(old_peer) {
                    unlinked.push(old_peer.clone());
                }
            }
            let mut linked = Vec::new();
            for (new_peer, new_val) in &next_by_peer {
                let already_linked_same = prev_by_peer.get(new_peer) == Some(new_val)
                    && layout.edge_versions.get(new_peer).is_some_and(|v| v.linked);
                if !already_linked_same {
                    linked.push(new_peer.clone());
                }
            }

            if next_neighbors == layout.neighbors && unlinked.is_empty() && linked.is_empty() {
                (layout.neighbors.len(), false, linked, unlinked)
            } else {
                for old_peer in &unlinked {
                    Self::bump_edge_version(&mut layout, old_peer, &my_id, &peer_seen, false);
                }
                for new_peer in &linked {
                    Self::bump_edge_version(&mut layout, new_peer, &my_id, &peer_seen, true);
                }
                layout.neighbors = next_neighbors;
                layout.revision = layout.revision.saturating_add(1);
                save_topology_layout(&self.shared.cfg.data_dir, &layout).map_err(|e| {
                    CoreError::File(format!("failed to save topology_layout.json: {e}"))
                })?;
                (layout.neighbors.len(), true, linked, unlinked)
            }
        };

        for p in &linked_peers {
            self.clear_legacy_unlink_suppress(p);
        }
        for p in &unlinked_peers {
            self.suppress_legacy_unlink(p);
        }

        if changed {
            let policy = self.topology_policy();
            self.emit(UiEvent::topology_changed(
                policy.enabled,
                neighbors_count,
                now,
            ));
            self.record_audit(
                AuditCategory::Config,
                AuditSeverity::Info,
                "topology_layout_replaced",
                None::<String>,
                format!(
                    "Atomically replaced topology layout: {} neighbor(s), {} conflict(s)",
                    neighbors_count,
                    conflicts.len()
                ),
                true,
            );
            let node = self.clone_handle();
            tokio::spawn(async move {
                let _ = node.topology_broadcast_state().await;
            });
        }

        Ok(TopologyLayoutPutResult {
            ok: true,
            neighbors_count,
            conflicts,
            message: format!("topology layout updated ({neighbors_count} neighbors)"),
        })
    }

    /// Unlinks any peer attached to the specified local display edge.
    pub async fn topology_unlink_neighbor(
        &self,
        edge: DisplayEdge,
    ) -> Result<TopologyUnlinkReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        let my_id = self.shared.identity.device_id().to_string();
        let peer_topos = self
            .shared
            .peer_topologies
            .lock()
            .expect("peer_topologies")
            .clone();
        let peer_seen = Self::peer_seen_lamports(&peer_topos, &my_id);

        let (removed, neighbors_count, tombstoned_peer) = {
            let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
            let removed = layout.neighbors.remove(&edge);
            if removed.is_none() {
                return Ok(TopologyUnlinkReport {
                    ok: true,
                    edge,
                    message: format!("no neighbor linked at {:?}", edge),
                });
            }
            let removed_peer_id = removed.as_ref().map(|n| n.peer_id.clone());
            let mut tombstoned = None;
            if let Some(ref pid) = removed_peer_id {
                if !layout.neighbors.values().any(|n| &n.peer_id == pid) {
                    Self::bump_edge_version(&mut layout, pid, &my_id, &peer_seen, false);
                    tombstoned = Some(pid.clone());
                }
            }
            layout.revision = layout.revision.saturating_add(1);
            save_topology_layout(&self.shared.cfg.data_dir, &layout).map_err(|e| {
                CoreError::File(format!("failed to save topology_layout.json: {e}"))
            })?;
            (removed, layout.neighbors.len(), tombstoned)
        };

        if let Some(ref pid) = tombstoned_peer {
            self.suppress_legacy_unlink(pid);
        }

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
            layout.revision = layout.revision.saturating_add(1);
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
        let _bc_guard = self.shared.topology_broadcast_lock.lock().await;
        let now_ms = self.shared.clock.unix_ms();
        let my_id = self.shared.identity.device_id().to_string();
        self.topology_refresh_auto_display();
        let (display, neighbors, config, revision, edge_versions) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            (
                layout.display,
                layout.neighbors.clone(),
                layout.config,
                layout.revision,
                layout.edge_versions.clone(),
            )
        };

        let frame = TopologyStateFrame {
            device_id: my_id,
            display,
            neighbors,
            config,
            timestamp_ms: now_ms,
            revision,
            is_reply: false,
            edge_versions,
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
    /// has spatial neighbor links or CRDT edge tombstones configured and the peer
    /// is eligible. Keeps bare nodes (and unit tests with empty topology)
    /// wire-quiet on attach while ensuring configured topologies and tombstones
    /// sync automatically on connect.
    pub(crate) fn initial_topology_frame_for_peer(&self, peer: &DeviceId) -> Option<InnerFrame> {
        self.build_topology_frame_for_peer(peer, false, false)
    }

    pub(crate) fn build_topology_frame_for_peer(
        &self,
        peer: &DeviceId,
        is_reply: bool,
        include_when_empty: bool,
    ) -> Option<InnerFrame> {
        let policy = self.topology_policy();
        let profile = self.peer_profile(peer);
        if !policy.enabled || !policy.is_peer_eligible(&profile) {
            return None;
        }
        self.topology_refresh_auto_display();
        let (display, neighbors, config, revision, edge_versions) = {
            let layout = self.shared.topology_layout.lock().expect("topology_layout");
            if !include_when_empty && layout.neighbors.is_empty() && layout.edge_versions.is_empty()
            {
                return None;
            }
            (
                layout.display,
                layout.neighbors.clone(),
                layout.config,
                layout.revision,
                layout.edge_versions.clone(),
            )
        };
        let frame = TopologyStateFrame {
            device_id: self.shared.identity.device_id().to_string(),
            display,
            neighbors,
            config,
            timestamp_ms: self.shared.clock.unix_ms(),
            revision,
            is_reply,
            edge_versions,
        };
        frame.to_frame().ok()
    }

    /// Ingest and process an inbound TopologyStateFrame from a connected peer.
    pub fn receive_topology_state(&self, peer: &DeviceId, mut frame: TopologyStateFrame) {
        let now_ms = self.shared.clock.unix_ms();
        let peer_str = peer.to_string();
        let alias = self.peer_display_name(peer);

        let policy = self.topology_policy();
        let profile = self.peer_profile(peer);

        if !policy.enabled || !policy.is_peer_eligible(&profile) {
            debug!(peer = %peer, "topology state ignored: policy disabled or peer not eligible");
            return;
        }

        frame.sanitize();
        frame.device_id = peer_str.clone();

        if frame.revision > 0 {
            let mut revs = self
                .shared
                .topology_last_seen_rev
                .lock()
                .expect("topology_last_seen_rev");
            if let Some(&last_rev) = revs.get(&peer_str) {
                if frame.revision < last_rev || (frame.revision == last_rev && !frame.is_reply) {
                    debug!(
                        peer = %peer_str,
                        revision = frame.revision,
                        last_rev,
                        "dropping stale topology state frame"
                    );
                    return;
                }
            }
            revs.insert(peer_str.clone(), frame.revision);
        }

        let width = frame.display.width;
        let height = frame.display.height;
        let scale_factor = frame.display.scale_factor;

        let my_id = self.shared.identity.device_id().to_string();
        let can_auto_link = policy.auto_link_paired_peers && self.is_trusted(peer);
        let reciprocal = if can_auto_link {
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
                                offset: (-n.offset).clamp(
                                    TopologyValidator::MIN_OFFSET,
                                    TopologyValidator::MAX_OFFSET,
                                ),
                            },
                        )
                    })
            })
        } else {
            None
        };

        let is_legacy_peer = frame.revision == 0 && frame.edge_versions.is_empty();
        let in_ver = frame.edge_versions.get(&my_id).cloned();
        let is_reply_in = frame.is_reply;

        let peer_previously_linked_me = {
            let mut cache = self.shared.peer_topologies.lock().expect("peer_topologies");
            let prev = cache
                .get(&peer_str)
                .is_some_and(|old| old.neighbors.values().any(|n| n.peer_id == my_id));
            cache.insert(peer_str.clone(), frame);
            prev
        };

        let mut changed_linked = false;
        let mut changed_unlinked = false;
        let mut new_neighbors_count = 0usize;
        let mut linked_edge_info: Option<(DisplayEdge, EdgeNeighbor)> = None;
        let mut send_convergence_reply = false;

        if can_auto_link && is_legacy_peer {
            let suppressed = {
                let mut sup = self
                    .shared
                    .topology_unlink_suppress
                    .lock()
                    .expect("topology_unlink_suppress");
                if let Some(until) = sup.get(&peer_str) {
                    if std::time::Instant::now() < *until {
                        true
                    } else {
                        sup.remove(&peer_str);
                        false
                    }
                } else {
                    false
                }
            };
            if let Some((my_edge, neighbor)) = reciprocal {
                if suppressed {
                    if !is_reply_in {
                        send_convergence_reply = true;
                    }
                } else {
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
                        changed_linked = true;
                        new_neighbors_count = layout.neighbors.len();
                        linked_edge_info = Some((my_edge, neighbor));
                        if edge_updated && !is_reply_in {
                            send_convergence_reply = true;
                        }
                    }
                }
            } else {
                let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
                let has_peer_link = layout.neighbors.values().any(|n| n.peer_id == peer_str);
                if peer_previously_linked_me || has_peer_link {
                    let prev_len = layout.neighbors.len();
                    layout.neighbors.retain(|_, v| v.peer_id != peer_str);
                    if layout.neighbors.len() != prev_len {
                        let _ = save_topology_layout(&self.shared.cfg.data_dir, &layout);
                        changed_unlinked = true;
                        new_neighbors_count = layout.neighbors.len();
                    }
                }
            }
        } else if can_auto_link {
            let mut layout = self.shared.topology_layout.lock().expect("topology_layout");
            let loc_ver = layout.edge_versions.get(&peer_str).cloned();
            let eff_in_ver = in_ver.or_else(|| {
                if reciprocal.is_some() {
                    Some(PeerEdgeVersion {
                        lamport: 1,
                        writer_id: peer_str.clone(),
                        linked: true,
                    })
                } else {
                    None
                }
            });

            match (eff_in_ver, loc_ver) {
                (Some(iv), Some(lv)) => {
                    let in_key = (iv.lamport, &iv.writer_id);
                    let loc_key = (lv.lamport, &lv.writer_id);
                    if in_key > loc_key {
                        layout.edge_versions.insert(peer_str.clone(), iv.clone());
                        if iv.linked {
                            if let Some((my_edge, neighbor)) = reciprocal {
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
                                    changed_linked = true;
                                    linked_edge_info = Some((my_edge, neighbor));
                                }
                            }
                        } else {
                            let prev_len = layout.neighbors.len();
                            layout.neighbors.retain(|_, v| v.peer_id != peer_str);
                            if layout.neighbors.len() != prev_len {
                                changed_unlinked = true;
                            }
                        }
                        layout.revision = layout.revision.saturating_add(1);
                        let _ = save_topology_layout(&self.shared.cfg.data_dir, &layout);
                        new_neighbors_count = layout.neighbors.len();
                    } else if in_key < loc_key {
                        if !is_reply_in {
                            send_convergence_reply = true;
                        }
                    } else if iv.linked {
                        if let Some((my_edge, neighbor)) = reciprocal {
                            if layout.neighbors.get(&my_edge).is_some_and(|existing| {
                                existing.peer_id == peer_str && existing != &neighbor
                            }) {
                                layout.neighbors.insert(my_edge, neighbor.clone());
                                layout.revision = layout.revision.saturating_add(1);
                                let _ = save_topology_layout(&self.shared.cfg.data_dir, &layout);
                                changed_linked = true;
                                linked_edge_info = Some((my_edge, neighbor));
                                new_neighbors_count = layout.neighbors.len();
                            }
                        }
                    }
                }
                (Some(iv), None) => {
                    layout.edge_versions.insert(peer_str.clone(), iv.clone());
                    if iv.linked {
                        if let Some((my_edge, neighbor)) = reciprocal {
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
                                changed_linked = true;
                                linked_edge_info = Some((my_edge, neighbor));
                            }
                        }
                    } else {
                        let prev_len = layout.neighbors.len();
                        layout.neighbors.retain(|_, v| v.peer_id != peer_str);
                        if layout.neighbors.len() != prev_len {
                            changed_unlinked = true;
                        }
                    }
                    layout.revision = layout.revision.saturating_add(1);
                    let _ = save_topology_layout(&self.shared.cfg.data_dir, &layout);
                    new_neighbors_count = layout.neighbors.len();
                }
                (None, Some(_lv)) => {
                    if !is_reply_in {
                        send_convergence_reply = true;
                    }
                }
                (None, None) => {
                    let has_peer_link = layout.neighbors.values().any(|n| n.peer_id == peer_str);
                    if peer_previously_linked_me || has_peer_link {
                        let prev_len = layout.neighbors.len();
                        layout.neighbors.retain(|_, v| v.peer_id != peer_str);
                        if layout.neighbors.len() != prev_len {
                            layout.edge_versions.insert(
                                peer_str.clone(),
                                PeerEdgeVersion {
                                    lamport: 1,
                                    writer_id: peer_str.clone(),
                                    linked: false,
                                },
                            );
                            layout.revision = layout.revision.saturating_add(1);
                            let _ = save_topology_layout(&self.shared.cfg.data_dir, &layout);
                            changed_unlinked = true;
                            new_neighbors_count = layout.neighbors.len();
                        }
                    }
                }
            }
        }

        if changed_linked {
            self.emit(UiEvent::topology_changed(
                policy.enabled,
                new_neighbors_count,
                now_ms,
            ));
            if let Some((my_edge, neighbor)) = linked_edge_info {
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
            }
        } else if changed_unlinked {
            self.emit(UiEvent::topology_changed(
                policy.enabled,
                new_neighbors_count,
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

        if (changed_linked || changed_unlinked) && !is_legacy_peer {
            let node = self.clone_handle();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = node.topology_broadcast_state().await;
                });
            }
        } else if (send_convergence_reply || (changed_linked && is_legacy_peer)) && !is_reply_in {
            let node = self.clone_handle();
            let target = peer.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if let Some(reply) = node.build_topology_frame_for_peer(&target, true, true) {
                        let _ = node.send_to(&target, reply).await;
                    }
                });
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
        let Some(inner) = self.build_topology_frame_for_peer(peer, true, true) else {
            return;
        };

        let node = self.clone_handle();
        let target = peer.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = node.send_to(&target, inner).await;
            });
        }
    }
}

#[cfg(test)]
mod auto_display_tests {
    use super::{apply_display_probe, TopologyLayout};
    use std::collections::HashMap;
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
                revision: 0,
                is_reply: false,
                edge_versions: HashMap::new(),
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
                revision: 0,
                is_reply: false,
                edge_versions: HashMap::new(),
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
                revision: 0,
                is_reply: false,
                edge_versions: HashMap::new(),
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
                revision: 0,
                is_reply: false,
                edge_versions: HashMap::new(),
            },
        );
        assert!(win.topology_layout().neighbors.is_empty());

        win.shutdown();
        mac.shutdown();
        let _ = std::fs::remove_dir_all(dir_win);
        let _ = std::fs::remove_dir_all(dir_mac);
    }

    fn trust_each_other(a: &crate::Node, b: &crate::Node, alias_for_b: &str, alias_for_a: &str) {
        use tetherly_core::TrustStore;
        let a_id = a.identity().device_id();
        let b_id = b.identity().device_id();
        a.shared
            .trust
            .lock()
            .unwrap()
            .put(tetherly_core::TrustedPeer {
                device_id: b_id.clone(),
                alias: alias_for_b.into(),
                id_pk: *b.identity().id_pk(),
                n_pk: *b.identity().n_pk(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
        b.shared
            .trust
            .lock()
            .unwrap()
            .put(tetherly_core::TrustedPeer {
                device_id: a_id.clone(),
                alias: alias_for_a.into(),
                id_pk: *a.identity().id_pk(),
                n_pk: *a.identity().n_pk(),
                paired_at: 1,
                revoked: false,
            })
            .unwrap();
    }

    fn snapshot_frame(node: &crate::Node, is_reply: bool) -> tetherly_core::TopologyStateFrame {
        let layout = node.shared.topology_layout.lock().unwrap().clone();
        tetherly_core::TopologyStateFrame {
            device_id: node.identity().device_id().to_string(),
            display: layout.display,
            neighbors: layout.neighbors,
            config: layout.config,
            timestamp_ms: node.shared.clock.unix_ms(),
            revision: layout.revision,
            is_reply,
            edge_versions: layout.edge_versions,
        }
    }

    #[tokio::test]
    async fn crdt_40ms_dual_unlink_does_not_resurrect_edge() {
        use tetherly_core::DisplayEdge;
        let (a, dir_a) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-dual-unlink-a");
        let (b, dir_b) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-dual-unlink-b");
        trust_each_other(&a, &b, "B", "A");

        let a_id = a.identity().device_id();
        let b_id = b.identity().device_id();

        // Both converge on A:Right <-> B:Left at lamport=1.
        a.topology_link_neighbor(
            DisplayEdge::Right,
            b_id.as_str(),
            Some(DisplayEdge::Left),
            None,
        )
        .await
        .unwrap();
        b.receive_topology_state(a_id, snapshot_frame(&a, false));
        assert_eq!(b.topology_layout().neighbors.len(), 1);

        // Simulate A unlinking B while an in-flight pre-unlink frame from B (rev=1, linked=true)
        // arrives 40ms later, and then B also unlinks A.
        let stale_b_frame = snapshot_frame(&b, false);
        a.topology_unlink_neighbor(DisplayEdge::Right)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        a.receive_topology_state(b_id, stale_b_frame);
        assert!(
            a.topology_layout().neighbors.is_empty(),
            "stale pre-unlink frame from B must never resurrect unlinked edge on A"
        );

        b.topology_unlink_neighbor(DisplayEdge::Left).await.unwrap();
        a.receive_topology_state(b_id, snapshot_frame(&b, false));
        b.receive_topology_state(a_id, snapshot_frame(&a, false));
        assert!(a.topology_layout().neighbors.is_empty());
        assert!(b.topology_layout().neighbors.is_empty());

        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[tokio::test]
    async fn crdt_concurrent_link_conflict_converges_without_livelock() {
        use tetherly_core::DisplayEdge;
        let (a, dir_a) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-conflict-a");
        let (b, dir_b) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-conflict-b");
        trust_each_other(&a, &b, "B", "A");

        let a_id = a.identity().device_id();
        let b_id = b.identity().device_id();

        // Concurrent conflicting writes at lamport=1:
        // A links B on A:Right -> B:Left; B links A on B:Top -> A:Bottom.
        a.topology_link_neighbor(
            DisplayEdge::Right,
            b_id.as_str(),
            Some(DisplayEdge::Left),
            Some(10),
        )
        .await
        .unwrap();
        b.topology_link_neighbor(
            DisplayEdge::Top,
            a_id.as_str(),
            Some(DisplayEdge::Bottom),
            Some(20),
        )
        .await
        .unwrap();

        let frame_a = snapshot_frame(&a, false);
        let frame_b = snapshot_frame(&b, false);
        a.receive_topology_state(b_id, frame_b);
        b.receive_topology_state(a_id, frame_a);

        // Lexicographically greater writer_id wins deterministically at equal lamport.
        let a_rev_after = a.shared.topology_layout.lock().unwrap().revision;
        let b_rev_after = b.shared.topology_layout.lock().unwrap().revision;
        // Re-exchange settled frames with is_reply=true -> must not mutate or bump revision.
        a.receive_topology_state(b_id, snapshot_frame(&b, true));
        b.receive_topology_state(a_id, snapshot_frame(&a, true));
        assert_eq!(
            a.shared.topology_layout.lock().unwrap().revision,
            a_rev_after
        );
        assert_eq!(
            b.shared.topology_layout.lock().unwrap().revision,
            b_rev_after
        );

        // Both must agree on the winner's version.
        let va = a
            .shared
            .topology_layout
            .lock()
            .unwrap()
            .edge_versions
            .get(b_id.as_str())
            .cloned()
            .unwrap();
        let vb = b
            .shared
            .topology_layout
            .lock()
            .unwrap()
            .edge_versions
            .get(a_id.as_str())
            .cloned()
            .unwrap();
        assert_eq!(va, vb);

        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[tokio::test]
    async fn crdt_offline_unlink_survives_reconnect_initial_sync() {
        use tetherly_core::DisplayEdge;
        let (a, dir_a) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-offline-a");
        let (b, dir_b) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-offline-b");
        trust_each_other(&a, &b, "B", "A");

        let a_id = a.identity().device_id();
        let b_id = b.identity().device_id();

        a.topology_link_neighbor(
            DisplayEdge::Right,
            b_id.as_str(),
            Some(DisplayEdge::Left),
            None,
        )
        .await
        .unwrap();
        b.receive_topology_state(a_id, snapshot_frame(&a, false));
        assert_eq!(b.topology_layout().neighbors.len(), 1);

        // A unlinks B while B is offline.
        a.topology_unlink_neighbor(DisplayEdge::Right)
            .await
            .unwrap();
        assert!(a.initial_topology_frame_for_peer(b_id).is_some());

        // On reconnect, B sends its old frame (lamport=1, linked=true) and A sends its tombstone (lamport=2, linked=false).
        let old_b = snapshot_frame(&b, false);
        let tombstone_a = snapshot_frame(&a, false);
        a.receive_topology_state(b_id, old_b);
        assert!(a.topology_layout().neighbors.is_empty());
        b.receive_topology_state(a_id, tombstone_a);
        assert!(b.topology_layout().neighbors.is_empty());

        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[tokio::test]
    async fn crdt_three_node_propagation_updates_peer_topology_cache() {
        use tetherly_core::DisplayEdge;
        let (a, dir_a) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-3n-a");
        let (b, dir_b) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-3n-b");
        let (c, dir_c) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-crdt-3n-c");
        trust_each_other(&a, &b, "B", "A");
        trust_each_other(&b, &c, "C", "B");
        trust_each_other(&a, &c, "C", "A");

        let a_id = a.identity().device_id();
        let b_id = b.identity().device_id();
        let c_id = c.identity().device_id();

        // A links B, B adopts A, then B links C and C receives B's topology containing B->A and B->C.
        a.topology_link_neighbor(
            DisplayEdge::Right,
            b_id.as_str(),
            Some(DisplayEdge::Left),
            None,
        )
        .await
        .unwrap();
        b.receive_topology_state(a_id, snapshot_frame(&a, false));
        b.topology_link_neighbor(
            DisplayEdge::Right,
            c_id.as_str(),
            Some(DisplayEdge::Left),
            None,
        )
        .await
        .unwrap();
        c.receive_topology_state(b_id, snapshot_frame(&b, false));

        let c_knows_b = c.topology_peers();
        let b_entry = c_knows_b
            .peers
            .iter()
            .find(|p| p.peer_id == b_id.as_str())
            .expect("C has B in peer_topologies");
        assert_eq!(
            b_entry.neighbors.get(&DisplayEdge::Left).unwrap().peer_id,
            a_id.as_str()
        );
        assert_eq!(
            b_entry.neighbors.get(&DisplayEdge::Right).unwrap().peer_id,
            c_id.as_str()
        );

        a.shutdown();
        b.shutdown();
        c.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
        let _ = std::fs::remove_dir_all(dir_c);
    }

    #[tokio::test]
    async fn legacy_v061_peer_unlink_suppressed_for_five_seconds() {
        use tetherly_core::{DisplayEdge, EdgeCrossingConfig, EdgeNeighbor, TopologyStateFrame};
        let (a, dir_a) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-legacy-sup-a");
        let (b, dir_b) =
            crate::runtime::clipboard_policy_tests::temp_test_node("topo-legacy-sup-b");
        trust_each_other(&a, &b, "B", "A");

        let a_id = a.identity().device_id();
        let b_id = b.identity().device_id();

        a.topology_link_neighbor(
            DisplayEdge::Right,
            b_id.as_str(),
            Some(DisplayEdge::Left),
            None,
        )
        .await
        .unwrap();
        a.topology_unlink_neighbor(DisplayEdge::Right)
            .await
            .unwrap();

        // Legacy v0.6.1 peer frame (revision=0, edge_versions empty) still linking A must be suppressed.
        let mut legacy_neighbors = std::collections::HashMap::new();
        legacy_neighbors.insert(
            DisplayEdge::Left,
            EdgeNeighbor {
                peer_id: a_id.to_string(),
                peer_edge: DisplayEdge::Right,
                offset: 0,
            },
        );
        a.receive_topology_state(
            b_id,
            TopologyStateFrame {
                device_id: b_id.to_string(),
                display: DisplayRect::new(1920, 1080, 1.0),
                neighbors: legacy_neighbors,
                config: EdgeCrossingConfig::default(),
                timestamp_ms: 500,
                revision: 0,
                is_reply: false,
                edge_versions: std::collections::HashMap::new(),
            },
        );
        assert!(
            a.topology_layout().neighbors.is_empty(),
            "legacy reciprocal frame within 5s of local unlink must be suppressed"
        );

        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[tokio::test]
    async fn atomic_replace_neighbors_and_replace_other_edges() {
        use tetherly_core::DisplayEdge;
        let (a, dir_a) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-replace-a");
        let (b, dir_b) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-replace-b");
        let (c, dir_c) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-replace-c");
        trust_each_other(&a, &b, "B", "A");
        trust_each_other(&a, &c, "C", "A");

        let b_id = b.identity().device_id();
        let c_id = c.identity().device_id();

        let put_rep = a
            .topology_replace_neighbors(vec![
                (
                    DisplayEdge::Left,
                    b_id.to_string(),
                    Some(DisplayEdge::Right),
                    Some(10),
                ),
                (
                    DisplayEdge::Right,
                    c_id.to_string(),
                    Some(DisplayEdge::Left),
                    Some(-20),
                ),
            ])
            .await
            .unwrap();
        assert_eq!(put_rep.neighbors_count, 2);
        assert_eq!(a.topology_layout().neighbors.len(), 2);

        // replace_other_edges=true atomically drops C and leaves only B on Top.
        let link_rep = a
            .topology_link_neighbor_with_options(
                DisplayEdge::Top,
                b_id.as_str(),
                Some(DisplayEdge::Bottom),
                Some(5),
                true,
            )
            .await
            .unwrap();
        assert_eq!(link_rep.edge, DisplayEdge::Top);
        let layout_after = a.topology_layout();
        assert_eq!(layout_after.neighbors.len(), 1);
        assert_eq!(
            layout_after
                .neighbors
                .get(&DisplayEdge::Top)
                .unwrap()
                .peer_id,
            b_id.as_str()
        );
        assert_eq!(
            a.shared
                .topology_layout
                .lock()
                .unwrap()
                .edge_versions
                .get(c_id.as_str())
                .map(|v| v.linked),
            Some(false)
        );

        a.shutdown();
        b.shutdown();
        c.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
        let _ = std::fs::remove_dir_all(dir_c);
    }

    #[tokio::test]
    async fn config_update_bumps_revision_and_sync_reply_at_same_rev_refreshes_peer() {
        use tetherly_core::DisplayEdge;
        let (a, dir_a) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-rev-cfg-a");
        let (b, dir_b) = crate::runtime::clipboard_policy_tests::temp_test_node("topo-rev-cfg-b");
        trust_each_other(&a, &b, "B", "A");
        let a_id = a.identity().device_id();
        let b_id = b.identity().device_id();

        a.topology_link_neighbor(
            DisplayEdge::Right,
            b_id.as_str(),
            Some(DisplayEdge::Left),
            None,
        )
        .await
        .unwrap();
        b.receive_topology_state(a_id, snapshot_frame(&a, false));

        // Explicit sync reply (is_reply=true at same revision) must still be accepted,
        // while a duplicate non-reply broadcast at the same revision is suppressed.
        let mut updated_same_rev = snapshot_frame(&a, true);
        updated_same_rev.display = DisplayRect::new(2560, 1440, 2.0);
        b.receive_topology_state(a_id, updated_same_rev);
        let peer_after_reply = b
            .topology_peers()
            .peers
            .into_iter()
            .find(|p| p.peer_id == a_id.as_str())
            .expect("peer entry after reply");
        assert_eq!(peer_after_reply.display, DisplayRect::new(2560, 1440, 2.0));

        let rev_before_cfg = a.shared.topology_layout.lock().unwrap().revision;
        a.topology_update_config(
            Some(25),
            None,
            None,
            None,
            Some(3840),
            Some(2160),
            Some(2.0),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(a.shared.topology_layout.lock().unwrap().revision > rev_before_cfg);
        b.receive_topology_state(a_id, snapshot_frame(&a, false));
        let peer_after_cfg = b
            .topology_peers()
            .peers
            .into_iter()
            .find(|p| p.peer_id == a_id.as_str())
            .expect("peer entry after config bump");
        assert_eq!(peer_after_cfg.display, DisplayRect::new(3840, 2160, 2.0));
        assert_eq!(peer_after_cfg.config.resistance_px, 25);

        a.shutdown();
        b.shutdown();
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }
}
