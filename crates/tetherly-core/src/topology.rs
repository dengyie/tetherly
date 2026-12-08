use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::frame::{InnerFrame, TYPE_TOPOLOGY_STATE, TYPE_TOPOLOGY_SYNC_REQ};

/// Represents a screen border edge where cursor transitions occur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl DisplayEdge {
    /// Returns the geometrically opposing edge.
    pub fn opposite(&self) -> Self {
        match self {
            DisplayEdge::Left => DisplayEdge::Right,
            DisplayEdge::Right => DisplayEdge::Left,
            DisplayEdge::Top => DisplayEdge::Bottom,
            DisplayEdge::Bottom => DisplayEdge::Top,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            DisplayEdge::Left => "left",
            DisplayEdge::Right => "right",
            DisplayEdge::Top => "top",
            DisplayEdge::Bottom => "bottom",
        }
    }
}

impl fmt::Display for DisplayEdge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for DisplayEdge {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => Ok(DisplayEdge::Left),
            "right" => Ok(DisplayEdge::Right),
            "top" | "up" => Ok(DisplayEdge::Top),
            "bottom" | "down" => Ok(DisplayEdge::Bottom),
            _ => Err(CoreError::InvalidPin),
        }
    }
}

/// Logical display resolution and scale factor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DisplayRect {
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_scale_factor")]
    pub scale_factor: f32,
}

fn default_scale_factor() -> f32 {
    1.0
}

impl DisplayRect {
    pub fn new(width: u32, height: u32, scale_factor: f32) -> Self {
        Self {
            width: TopologyValidator::clamp_dimension(width, true),
            height: TopologyValidator::clamp_dimension(height, false),
            scale_factor: TopologyValidator::clamp_scale(scale_factor),
        }
    }

    pub fn sanitize(&mut self) {
        self.width = TopologyValidator::clamp_dimension(self.width, true);
        self.height = TopologyValidator::clamp_dimension(self.height, false);
        self.scale_factor = TopologyValidator::clamp_scale(self.scale_factor);
    }
}

impl Default for DisplayRect {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
        }
    }
}

/// Description of an adjacent peer linked to a specific edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeNeighbor {
    pub peer_id: String,
    pub peer_edge: DisplayEdge,
    #[serde(default)]
    pub offset: i32,
}

/// Tuning parameters governing cursor edge switching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeCrossingConfig {
    #[serde(default = "default_resistance")]
    pub resistance_px: u32,
    #[serde(default = "default_delay_ms")]
    pub delay_ms: u32,
    #[serde(default = "default_corner_lock")]
    pub corner_lock_size_px: u32,
    #[serde(default)]
    pub wrap_around: bool,
    /// Speed-aware edge redundancy band (px): crossing the Top/Bottom edge
    /// requires EITHER a fast push (single-event |delta| >=
    /// `fast_push_delta_px`) OR the cursor to settle inside the first
    /// `band_px` of the edge for `slow_dwell_ms` without further into-edge
    /// motion. Left/Right keep the legacy instant behavior. The band keeps a
    /// slow glide into the macOS menu bar / Windows task bar on the local
    /// screen instead of teleporting the seat across (production complaint:
    /// trackpad glide toward the menu bar never stopped).
    #[serde(default = "default_redundancy_band_px")]
    pub redundancy_band_px: u32,
    #[serde(default = "default_slow_dwell_ms")]
    pub slow_dwell_ms: u32,
    #[serde(default = "default_fast_push_delta_px")]
    pub fast_push_delta_px: u32,
    /// Entry return grace (ms, v0.2.31/v0.2.32): after this node's cursor
    /// crosses INTO the peer, the sustained push required to return to the
    /// local screen starts at 4x the base threshold and decays linearly to
    /// the base over this long. The entry placement parks the cursor ON the
    /// peer's shared edge, so the hand's residual momentum right after the
    /// crossing otherwise satisfies the 12 px / 600 ms return push and
    /// bounces the seat back within seconds (production 2026-11-13). 0
    /// disables the ramp (legacy instant return).
    #[serde(default = "default_entry_return_grace_ms")]
    pub entry_return_grace_ms: u32,
    /// Remote cursor speed in percent (v0.2.32). Remote-seat deltas are
    /// normalized against the PEER screen size carried by the tunnel
    /// accept, so 100 moves the peer cursor 1 px per local px; values
    /// above/below speed it up/slow it down. Clamped to
    /// `TopologyValidator::MIN/MAX_REMOTE_SPEED_PERCENT`.
    #[serde(default = "default_remote_speed_percent")]
    pub remote_speed_percent: u32,
}

fn default_resistance() -> u32 {
    15
}

fn default_delay_ms() -> u32 {
    100
}

fn default_corner_lock() -> u32 {
    30
}

fn default_redundancy_band_px() -> u32 {
    24
}

fn default_slow_dwell_ms() -> u32 {
    120
}

fn default_fast_push_delta_px() -> u32 {
    6
}

fn default_entry_return_grace_ms() -> u32 {
    3000
}

fn default_remote_speed_percent() -> u32 {
    100
}

impl Default for EdgeCrossingConfig {
    fn default() -> Self {
        Self {
            resistance_px: 15,
            delay_ms: 100,
            corner_lock_size_px: 30,
            wrap_around: false,
            redundancy_band_px: 24,
            slow_dwell_ms: 120,
            fast_push_delta_px: 6,
            entry_return_grace_ms: 3000,
            remote_speed_percent: 100,
        }
    }
}

impl EdgeCrossingConfig {
    pub fn sanitize(&mut self) {
        self.resistance_px = TopologyValidator::clamp_resistance(self.resistance_px);
        self.delay_ms = TopologyValidator::clamp_delay(self.delay_ms);
        self.corner_lock_size_px = TopologyValidator::clamp_corner_lock(self.corner_lock_size_px);
        self.redundancy_band_px = TopologyValidator::clamp_redundancy_band(self.redundancy_band_px);
        self.slow_dwell_ms = TopologyValidator::clamp_slow_dwell(self.slow_dwell_ms);
        self.fast_push_delta_px = TopologyValidator::clamp_fast_push_delta(self.fast_push_delta_px);
        self.entry_return_grace_ms =
            TopologyValidator::clamp_entry_return_grace(self.entry_return_grace_ms);
        self.remote_speed_percent =
            TopologyValidator::clamp_remote_speed_percent(self.remote_speed_percent);
    }
}

/// Per-peer CRDT edge version tracked across nodes so concurrent link/unlink
/// and offline restarts converge deterministically without resurrecting stale edges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerEdgeVersion {
    pub lamport: u64,
    pub writer_id: String,
    pub linked: bool,
}

/// Wire frame broadcasting or reporting spatial display topology and neighbors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopologyStateFrame {
    pub device_id: String,
    pub display: DisplayRect,
    #[serde(default)]
    pub neighbors: HashMap<DisplayEdge, EdgeNeighbor>,
    #[serde(default)]
    pub config: EdgeCrossingConfig,
    #[serde(default)]
    pub timestamp_ms: u64,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub is_reply: bool,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub edge_versions: HashMap<String, PeerEdgeVersion>,
}

impl TopologyStateFrame {
    pub fn sanitize(&mut self) {
        self.display.sanitize();
        self.config.sanitize();
        // §181: fall back to the last char boundary instead of a bare
        // `String::truncate(64)` — a hostile peer_id whose multi-byte
        // character spans byte 64 panicked the session task on the
        // assertion (one authenticated frame killed the session).
        crate::frame::truncate_utf8(&mut self.device_id, 64);
        for neighbor in self.neighbors.values_mut() {
            crate::frame::truncate_utf8(&mut neighbor.peer_id, 64);
            neighbor.offset = neighbor
                .offset
                .clamp(TopologyValidator::MIN_OFFSET, TopologyValidator::MAX_OFFSET);
        }
        let raw_versions = std::mem::take(&mut self.edge_versions);
        for (mut k, mut v) in raw_versions.into_iter().take(128) {
            crate::frame::truncate_utf8(&mut k, 64);
            crate::frame::truncate_utf8(&mut v.writer_id, 64);
            self.edge_versions.insert(k, v);
        }
    }

    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        let payload = serde_json::to_vec(self).map_err(|_| CoreError::PayloadTooLarge)?;
        InnerFrame::new(TYPE_TOPOLOGY_STATE, payload)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        serde_json::from_slice(payload).map_err(|_| CoreError::TruncatedFrame)
    }
}

/// Wire frame requesting a remote peer to reply with its current TopologyStateFrame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopologySyncReqFrame {
    pub request_id: String,
    #[serde(default)]
    pub timestamp_ms: u64,
}

impl TopologySyncReqFrame {
    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        let payload = serde_json::to_vec(self).map_err(|_| CoreError::PayloadTooLarge)?;
        InnerFrame::new(TYPE_TOPOLOGY_SYNC_REQ, payload)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        serde_json::from_slice(payload).map_err(|_| CoreError::TruncatedFrame)
    }
}

/// Validation rules and bounds enforcement for spatial multi-display topology.
pub struct TopologyValidator;

impl TopologyValidator {
    pub const MIN_WIDTH: u32 = 320;
    pub const MAX_WIDTH: u32 = 15360; // 16K
    pub const MIN_HEIGHT: u32 = 240;
    pub const MAX_HEIGHT: u32 = 8640;

    pub const MIN_OFFSET: i32 = -4096;
    pub const MAX_OFFSET: i32 = 4096;

    pub const MIN_SCALE: f32 = 0.5;
    pub const MAX_SCALE: f32 = 4.0;

    pub const MAX_RESISTANCE_PX: u32 = 100;
    pub const MAX_DELAY_MS: u32 = 1000;
    pub const MAX_CORNER_LOCK_PX: u32 = 100;
    pub const MAX_REDUNDANCY_BAND_PX: u32 = 200;
    pub const MAX_SLOW_DWELL_MS: u32 = 2000;
    pub const MAX_FAST_PUSH_DELTA_PX: u32 = 100;
    pub const MAX_ENTRY_RETURN_GRACE_MS: u32 = 5000;
    pub const MIN_REMOTE_SPEED_PERCENT: u32 =
        *crate::InputServer::REMOTE_SPEED_PERCENT_RANGE.start();
    pub const MAX_REMOTE_SPEED_PERCENT: u32 = *crate::InputServer::REMOTE_SPEED_PERCENT_RANGE.end();

    pub fn clamp_dimension(val: u32, is_width: bool) -> u32 {
        if is_width {
            val.clamp(Self::MIN_WIDTH, Self::MAX_WIDTH)
        } else {
            val.clamp(Self::MIN_HEIGHT, Self::MAX_HEIGHT)
        }
    }

    pub fn clamp_width(val: u32) -> u32 {
        Self::clamp_dimension(val, true)
    }

    pub fn clamp_height(val: u32) -> u32 {
        Self::clamp_dimension(val, false)
    }

    pub fn clamp_scale(val: f32) -> f32 {
        if val.is_nan() || val < Self::MIN_SCALE {
            Self::MIN_SCALE
        } else if val > Self::MAX_SCALE {
            Self::MAX_SCALE
        } else {
            val
        }
    }

    pub fn clamp_resistance(val: u32) -> u32 {
        val.min(Self::MAX_RESISTANCE_PX)
    }

    pub fn clamp_delay(val: u32) -> u32 {
        val.min(Self::MAX_DELAY_MS)
    }

    pub fn clamp_corner_lock(val: u32) -> u32 {
        val.min(Self::MAX_CORNER_LOCK_PX)
    }

    pub fn clamp_redundancy_band(val: u32) -> u32 {
        val.min(Self::MAX_REDUNDANCY_BAND_PX)
    }

    pub fn clamp_slow_dwell(val: u32) -> u32 {
        val.min(Self::MAX_SLOW_DWELL_MS)
    }

    pub fn clamp_fast_push_delta(val: u32) -> u32 {
        val.min(Self::MAX_FAST_PUSH_DELTA_PX)
    }

    pub fn clamp_entry_return_grace(val: u32) -> u32 {
        val.min(Self::MAX_ENTRY_RETURN_GRACE_MS)
    }

    pub fn clamp_remote_speed_percent(val: u32) -> u32 {
        val.clamp(
            Self::MIN_REMOTE_SPEED_PERCENT,
            Self::MAX_REMOTE_SPEED_PERCENT,
        )
    }

    pub fn sanitize_peer_id(peer_id: &str) -> Result<String, CoreError> {
        let trimmed = peer_id.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err(CoreError::InvalidPin);
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(CoreError::InvalidPin);
        }
        Ok(trimmed.to_string())
    }

    pub fn sanitize_request_id(req_id: &str) -> Result<String, CoreError> {
        let trimmed = req_id.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err(CoreError::InvalidPin);
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(CoreError::InvalidPin);
        }
        Ok(trimmed.to_string())
    }

    /// Checks if a cursor coordinate (x, y) falls inside the corner lock exclusion zone.
    pub fn is_in_corner_zone(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        corner_lock_size: u32,
    ) -> bool {
        if corner_lock_size == 0 {
            return false;
        }
        let lock = corner_lock_size as i32;
        let w = width as i32;
        let h = height as i32;

        let left = x < lock;
        let right = x >= w - lock;
        let top = y < lock;
        let bottom = y >= h - lock;

        (left && top) || (right && top) || (left && bottom) || (right && bottom)
    }
}

/// Computes the proportional entry coordinates on the target display when exiting
/// from a local display's border edge.
pub fn map_edge_exit_to_entry(
    local_display: &DisplayRect,
    local_edge: DisplayEdge,
    exit_pos: (i32, i32),
    remote_display: &DisplayRect,
    remote_edge: DisplayEdge,
    offset: i32,
) -> (i32, i32) {
    // Basis (w-1), matching the engine's norm/denorm and the target sink's
    // pixel mapping; round to nearest, not truncate — a truncating map with
    // a different basis shears every round trip in one direction, so
    // repeated crossings visibly walk the cursor.
    let lw = (local_display.width.max(1) - 1) as f32;
    let lh = (local_display.height.max(1) - 1) as f32;
    let rw = (remote_display.width.max(1) - 1) as f32;
    let rh = (remote_display.height.max(1) - 1) as f32;
    let scale = |frac: f32, dim: f32| -> i32 { (frac * dim).round() as i32 };

    let (exit_x, exit_y) = exit_pos;

    match (local_edge, remote_edge) {
        // Horizontal: Left/Right to Left/Right
        (DisplayEdge::Right, DisplayEdge::Left) => {
            let frac_y = (exit_y as f32 / lh).clamp(0.0, 1.0);
            let entry_y = scale(frac_y, rh) + offset;
            (
                0,
                entry_y.clamp(0, remote_display.height.saturating_sub(1) as i32),
            )
        }
        (DisplayEdge::Left, DisplayEdge::Right) => {
            let frac_y = (exit_y as f32 / lh).clamp(0.0, 1.0);
            let entry_y = scale(frac_y, rh) + offset;
            (
                remote_display.width.saturating_sub(1) as i32,
                entry_y.clamp(0, remote_display.height.saturating_sub(1) as i32),
            )
        }
        // Vertical: Top/Bottom to Top/Bottom
        (DisplayEdge::Top, DisplayEdge::Bottom) => {
            let frac_x = (exit_x as f32 / lw).clamp(0.0, 1.0);
            let entry_x = scale(frac_x, rw) + offset;
            (
                entry_x.clamp(0, remote_display.width.saturating_sub(1) as i32),
                remote_display.height.saturating_sub(1) as i32,
            )
        }
        (DisplayEdge::Bottom, DisplayEdge::Top) => {
            let frac_x = (exit_x as f32 / lw).clamp(0.0, 1.0);
            let entry_x = scale(frac_x, rw) + offset;
            (
                entry_x.clamp(0, remote_display.width.saturating_sub(1) as i32),
                0,
            )
        }
        // Orthogonal or same edge fallback
        (DisplayEdge::Right, DisplayEdge::Right) => {
            let frac_y = (exit_y as f32 / lh).clamp(0.0, 1.0);
            let entry_y = scale(frac_y, rh) + offset;
            (
                remote_display.width.saturating_sub(1) as i32,
                entry_y.clamp(0, remote_display.height.saturating_sub(1) as i32),
            )
        }
        (DisplayEdge::Left, DisplayEdge::Left) => {
            let frac_y = (exit_y as f32 / lh).clamp(0.0, 1.0);
            let entry_y = scale(frac_y, rh) + offset;
            (
                0,
                entry_y.clamp(0, remote_display.height.saturating_sub(1) as i32),
            )
        }
        (DisplayEdge::Top, DisplayEdge::Top) => {
            let frac_x = (exit_x as f32 / lw).clamp(0.0, 1.0);
            let entry_x = scale(frac_x, rw) + offset;
            (
                entry_x.clamp(0, remote_display.width.saturating_sub(1) as i32),
                0,
            )
        }
        (DisplayEdge::Bottom, DisplayEdge::Bottom) => {
            let frac_x = (exit_x as f32 / lw).clamp(0.0, 1.0);
            let entry_x = scale(frac_x, rw) + offset;
            (
                entry_x.clamp(0, remote_display.width.saturating_sub(1) as i32),
                remote_display.height.saturating_sub(1) as i32,
            )
        }
        // Right to Top/Bottom — §181: same round-to-nearest `scale` as the
        // main branches above; the old `(frac * dim) as i32` truncation
        // sheared every round trip by one pixel on orthogonal topologies
        // (the exact drift the basis comment warns about).
        (DisplayEdge::Right, DisplayEdge::Top) => {
            let frac_y = (exit_y as f32 / lh).clamp(0.0, 1.0);
            let entry_x = scale(frac_y, rw) + offset;
            (
                entry_x.clamp(0, remote_display.width.saturating_sub(1) as i32),
                0,
            )
        }
        (DisplayEdge::Right, DisplayEdge::Bottom) => {
            let frac_y = (exit_y as f32 / lh).clamp(0.0, 1.0);
            let entry_x = scale(frac_y, rw) + offset;
            (
                entry_x.clamp(0, remote_display.width.saturating_sub(1) as i32),
                remote_display.height.saturating_sub(1) as i32,
            )
        }
        // Left to Top/Bottom
        (DisplayEdge::Left, DisplayEdge::Top) => {
            let frac_y = (exit_y as f32 / lh).clamp(0.0, 1.0);
            let entry_x = scale(frac_y, rw) + offset;
            (
                entry_x.clamp(0, remote_display.width.saturating_sub(1) as i32),
                0,
            )
        }
        (DisplayEdge::Left, DisplayEdge::Bottom) => {
            let frac_y = (exit_y as f32 / lh).clamp(0.0, 1.0);
            let entry_x = scale(frac_y, rw) + offset;
            (
                entry_x.clamp(0, remote_display.width.saturating_sub(1) as i32),
                remote_display.height.saturating_sub(1) as i32,
            )
        }
        // Top to Left/Right
        (DisplayEdge::Top, DisplayEdge::Left) => {
            let frac_x = (exit_x as f32 / lw).clamp(0.0, 1.0);
            let entry_y = scale(frac_x, rh) + offset;
            (
                0,
                entry_y.clamp(0, remote_display.height.saturating_sub(1) as i32),
            )
        }
        (DisplayEdge::Top, DisplayEdge::Right) => {
            let frac_x = (exit_x as f32 / lw).clamp(0.0, 1.0);
            let entry_y = scale(frac_x, rh) + offset;
            (
                remote_display.width.saturating_sub(1) as i32,
                entry_y.clamp(0, remote_display.height.saturating_sub(1) as i32),
            )
        }
        // Bottom to Left/Right
        (DisplayEdge::Bottom, DisplayEdge::Left) => {
            let frac_x = (exit_x as f32 / lw).clamp(0.0, 1.0);
            let entry_y = scale(frac_x, rh) + offset;
            (
                0,
                entry_y.clamp(0, remote_display.height.saturating_sub(1) as i32),
            )
        }
        (DisplayEdge::Bottom, DisplayEdge::Right) => {
            let frac_x = (exit_x as f32 / lw).clamp(0.0, 1.0);
            let entry_y = scale(frac_x, rh) + offset;
            (
                remote_display.width.saturating_sub(1) as i32,
                entry_y.clamp(0, remote_display.height.saturating_sub(1) as i32),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_display_edge_opposite_and_parsing() {
        assert_eq!(DisplayEdge::Left.opposite(), DisplayEdge::Right);
        assert_eq!(DisplayEdge::Right.opposite(), DisplayEdge::Left);
        assert_eq!(DisplayEdge::Top.opposite(), DisplayEdge::Bottom);
        assert_eq!(DisplayEdge::Bottom.opposite(), DisplayEdge::Top);

        assert_eq!("left".parse::<DisplayEdge>().unwrap(), DisplayEdge::Left);
        assert_eq!("RIGHT".parse::<DisplayEdge>().unwrap(), DisplayEdge::Right);
        assert_eq!("up".parse::<DisplayEdge>().unwrap(), DisplayEdge::Top);
        assert_eq!("down".parse::<DisplayEdge>().unwrap(), DisplayEdge::Bottom);
        assert!("invalid".parse::<DisplayEdge>().is_err());
    }

    #[test]
    fn test_topology_validator_clamping() {
        assert_eq!(TopologyValidator::clamp_dimension(100, true), 320);
        assert_eq!(TopologyValidator::clamp_dimension(20000, true), 15360);
        assert_eq!(TopologyValidator::clamp_dimension(50, false), 240);
        assert_eq!(TopologyValidator::clamp_dimension(10000, false), 8640);

        assert_eq!(TopologyValidator::clamp_scale(0.1), 0.5);
        assert_eq!(TopologyValidator::clamp_scale(5.0), 4.0);
        assert_eq!(TopologyValidator::clamp_resistance(150), 100);
        assert_eq!(TopologyValidator::clamp_delay(1500), 1000);
        assert_eq!(TopologyValidator::clamp_corner_lock(150), 100);

        assert!(TopologyValidator::sanitize_peer_id("peer-123_abc").is_ok());
        assert!(TopologyValidator::sanitize_peer_id("peer@bad").is_err());
        assert!(TopologyValidator::sanitize_peer_id("").is_err());
    }

    #[test]
    fn test_corner_lock_zone_detection() {
        // 1920x1080 with 30px corner lock
        assert!(TopologyValidator::is_in_corner_zone(10, 10, 1920, 1080, 30)); // Top-Left
        assert!(TopologyValidator::is_in_corner_zone(
            1910, 10, 1920, 1080, 30
        )); // Top-Right
        assert!(TopologyValidator::is_in_corner_zone(
            10, 1070, 1920, 1080, 30
        )); // Bottom-Left
        assert!(TopologyValidator::is_in_corner_zone(
            1910, 1070, 1920, 1080, 30
        )); // Bottom-Right

        // Middle edges are not in corner zone
        assert!(!TopologyValidator::is_in_corner_zone(
            1919, 540, 1920, 1080, 30
        )); // Mid-Right
        assert!(!TopologyValidator::is_in_corner_zone(
            0, 540, 1920, 1080, 30
        )); // Mid-Left
        assert!(!TopologyValidator::is_in_corner_zone(
            960, 0, 1920, 1080, 30
        )); // Mid-Top
        assert!(!TopologyValidator::is_in_corner_zone(
            960, 1079, 1920, 1080, 30
        )); // Mid-Bottom
    }

    #[test]
    fn test_map_edge_exit_to_entry_scaling() {
        let local = DisplayRect::new(1920, 1080, 1.0);
        let remote = DisplayRect::new(3840, 2160, 1.0);

        // Exit at Right midpoint (1919, 540) -> Enter Remote Left (0, 1081).
        // (540/1079)*2159 = 1081.08 -> rounds to 1081; the old truncating
        // map on a w basis gave 1080 and drifted on every round trip.
        let (rx, ry) = map_edge_exit_to_entry(
            &local,
            DisplayEdge::Right,
            (1919, 540),
            &remote,
            DisplayEdge::Left,
            0,
        );
        assert_eq!(rx, 0);
        assert_eq!(ry, 1081);

        // Exit at Top midpoint (960, 0) -> Enter Remote Bottom (1921, 2159).
        // (960/1919)*3839 = 1921.0 -> 1921 (round-to-nearest on the w-1 basis).
        let (rx, ry) = map_edge_exit_to_entry(
            &local,
            DisplayEdge::Top,
            (960, 0),
            &remote,
            DisplayEdge::Bottom,
            0,
        );
        assert_eq!(rx, 1921);
        assert_eq!(ry, 2159);
    }

    #[test]
    fn test_topology_frames_roundtrip() {
        let mut neighbors = HashMap::new();
        neighbors.insert(
            DisplayEdge::Right,
            EdgeNeighbor {
                peer_id: "peer_b".to_string(),
                peer_edge: DisplayEdge::Left,
                offset: 0,
            },
        );

        let frame = TopologyStateFrame {
            device_id: "peer_a".to_string(),
            display: DisplayRect::new(1920, 1080, 1.0),
            neighbors,
            config: EdgeCrossingConfig::default(),
            timestamp_ms: 123456789,
            revision: 3,
            is_reply: false,
            edge_versions: HashMap::from([(
                "peer_b".to_string(),
                PeerEdgeVersion {
                    lamport: 4,
                    writer_id: "peer_a".to_string(),
                    linked: true,
                },
            )]),
        };

        let inner = frame.to_frame().unwrap();
        assert_eq!(inner.ty, TYPE_TOPOLOGY_STATE);
        let decoded = TopologyStateFrame::from_payload(&inner.payload).unwrap();
        assert_eq!(decoded.device_id, "peer_a");
        assert_eq!(decoded.display.width, 1920);
        assert_eq!(
            decoded.neighbors.get(&DisplayEdge::Right).unwrap().peer_id,
            "peer_b"
        );

        let req = TopologySyncReqFrame {
            request_id: "req-999".to_string(),
            timestamp_ms: 123456789,
        };
        let inner_req = req.to_frame().unwrap();
        assert_eq!(inner_req.ty, TYPE_TOPOLOGY_SYNC_REQ);
        let decoded_req = TopologySyncReqFrame::from_payload(&inner_req.payload).unwrap();
        assert_eq!(decoded_req.request_id, "req-999");
    }

    /// v0.2.32: `remote_speed_percent` defaults to 100 (1:1 against the
    /// peer screen) both in `Default` and for persisted layouts written
    /// before the field existed; sanitize clamps it into the engine's
    /// accepted range so a bad value can never freeze the remote cursor.
    #[test]
    fn remote_speed_percent_defaults_and_clamps() {
        let cfg = EdgeCrossingConfig::default();
        assert_eq!(cfg.remote_speed_percent, 100);

        let legacy: EdgeCrossingConfig = serde_json::from_str(r#"{"resistance_px":15}"#).unwrap();
        assert_eq!(legacy.remote_speed_percent, 100);

        let mut low = EdgeCrossingConfig {
            remote_speed_percent: 0,
            ..Default::default()
        };
        low.sanitize();
        assert_eq!(
            low.remote_speed_percent,
            TopologyValidator::MIN_REMOTE_SPEED_PERCENT
        );
        let mut high = EdgeCrossingConfig {
            remote_speed_percent: 10_000,
            ..Default::default()
        };
        high.sanitize();
        assert_eq!(
            high.remote_speed_percent,
            TopologyValidator::MAX_REMOTE_SPEED_PERCENT
        );
        assert_eq!(TopologyValidator::clamp_remote_speed_percent(150), 150);
    }

    /// v0.2.32: the entry return grace now drives a decaying threshold
    /// instead of a hard cut, so the default is long enough (3 s) to cover
    /// the hand settling after a crossing without ever locking the seat.
    #[test]
    fn entry_return_grace_defaults_to_three_seconds() {
        assert_eq!(EdgeCrossingConfig::default().entry_return_grace_ms, 3000);
        let legacy: EdgeCrossingConfig = serde_json::from_str(r#"{"resistance_px":15}"#).unwrap();
        assert_eq!(legacy.entry_return_grace_ms, 3000);
    }

    /// §181: sanitize must never panic on hostile wire input. A peer_id
    /// whose multi-byte UTF-8 character spans byte boundary 64 made
    /// `String::truncate(64)` panic (`is_char_boundary` assertion) inside
    /// the session task — one frame from an authenticated peer killed the
    /// session. Truncation must fall back to the last char boundary.
    #[test]
    fn sanitize_truncates_multi_byte_ids_without_panic() {
        let mut frame = TopologyStateFrame {
            device_id: format!("{}中{}", "a".repeat(63), "文".repeat(10)),
            display: DisplayRect::default(),
            neighbors: HashMap::new(),
            config: EdgeCrossingConfig::default(),
            timestamp_ms: 0,
            revision: 0,
            is_reply: false,
            edge_versions: HashMap::new(),
        };
        frame.neighbors.insert(
            DisplayEdge::Right,
            EdgeNeighbor {
                peer_id: format!("{}中{}", "b".repeat(62), "文".repeat(10)),
                peer_edge: DisplayEdge::Left,
                offset: 0,
            },
        );
        frame.sanitize();
        assert!(frame.device_id.len() <= 64, "device_id must be capped");
        assert!(frame.device_id.is_char_boundary(frame.device_id.len()));
        for n in frame.neighbors.values() {
            assert!(n.peer_id.len() <= 64, "peer_id must be capped");
            assert!(n.peer_id.is_char_boundary(n.peer_id.len()));
        }
    }

    /// §181: the orthogonal / same-edge fallback branches must use the
    /// same round-to-nearest mapping as the main branches. The truncating
    /// `(frac * dim) as i32` shears every round trip by one pixel —
    /// exactly the drift the main-branch comment warns about — so a
    /// Right->Top topology walked the cursor with each crossing pair.
    #[test]
    fn orthogonal_entry_uses_round_to_nearest() {
        let local = DisplayRect::new(1920, 1080, 1.0);
        let remote = DisplayRect::new(3840, 2160, 1.0);

        // Right->Top maps the FREE axis exit_y (960/1079) onto the remote
        // width: (960/1079)*3839 = 3415.6 — truncates to 3415, rounds to
        // 3416. The old truncating fallback sheared one pixel per trip.
        let (rx, ry) = map_edge_exit_to_entry(
            &local,
            DisplayEdge::Right,
            (1919, 960),
            &remote,
            DisplayEdge::Top,
            0,
        );
        assert_eq!(ry, 0, "Right->Top enters at the top row");
        assert_eq!(rx, 3416, "orthogonal entry must round to nearest");

        // Top->Right maps exit_x onto the remote height. exit_x=1918:
        // (1918/1919)*2159 = 2157.875 in f32 — truncates to 2157, rounds
        // to 2158. The old truncating fallback sheared one pixel per trip.
        let (rx, ry) = map_edge_exit_to_entry(
            &local,
            DisplayEdge::Top,
            (1918, 0),
            &remote,
            DisplayEdge::Right,
            0,
        );
        assert_eq!(rx, 3839, "Top->Right enters at the right column");
        assert_eq!(ry, 2158, "orthogonal entry must round to nearest");

        // Same-edge fallback (Right->Right) shares the free-axis mapping.
        let (rx, ry) = map_edge_exit_to_entry(
            &local,
            DisplayEdge::Right,
            (1919, 540),
            &remote,
            DisplayEdge::Right,
            0,
        );
        assert_eq!(rx, 3839);
        assert_eq!(ry, 1081, "same-edge fallback must round to nearest");
    }

    #[test]
    fn legacy_topology_frame_without_crdt_fields_decodes_with_defaults() {
        let legacy_json = br#"{
            "device_id": "tdev_old",
            "display": {"width": 1920, "height": 1080, "scale_factor": 1.0},
            "neighbors": {},
            "config": {"resistance_px": 15},
            "timestamp_ms": 42
        }"#;
        let mut frame = TopologyStateFrame::from_payload(legacy_json).unwrap();
        assert_eq!(frame.revision, 0);
        assert!(!frame.is_reply);
        assert!(frame.edge_versions.is_empty());
        frame.sanitize();
    }
}
