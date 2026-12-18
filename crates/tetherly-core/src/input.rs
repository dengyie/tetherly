// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Desktop input protocol. Binary frames only — never JSON mouse/keyboard.
//! OS injection lives in tetherly-node; this module is OS-free.

use crate::error::CoreError;
use crate::frame::{InnerFrame, FLAG_MUST_UNDERSTAND, INNER_PAYLOAD_MAX};
use std::collections::VecDeque;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Input channel inner types. Not listed in the JSON control-plane table.
pub const TYPE_INPUT_ENTER: u16 = 0x0401;
pub const TYPE_INPUT_LEAVE: u16 = 0x0402;
pub const TYPE_INPUT_MOVE: u16 = 0x0403;
pub const TYPE_INPUT_BUTTON: u16 = 0x0404;
pub const TYPE_INPUT_WHEEL: u16 = 0x0405;
pub const TYPE_INPUT_KEY: u16 = 0x0406;
pub const TYPE_INPUT_CLIP_HINT: u16 = 0x0407;
pub const TYPE_INPUT_MOVE_FINE: u16 = 0x0408;
pub const TYPE_INPUT_UNICODE: u16 = 0x0409;
pub const TYPE_INPUT_TOUCH: u16 = 0x040A;
pub const TYPE_INPUT_DEVICE_ACTION: u16 = 0x040B;
/// Peer capability token advertising `TYPE_INPUT_UNICODE` support in `CapsUpdate`.
pub const INPUT_UNICODE_CAP: &str = "inputunicode=1";
/// Peer capability token advertising multi-touch `TYPE_INPUT_TOUCH` support.
pub const INPUT_TOUCH_CAP: &str = "inputtouch=1";
/// Peer capability token advertising `TYPE_INPUT_DEVICE_ACTION` support.
pub const MOBILE_ACTIONS_CAP: &str = "mobileactions=1";

pub const TOUCH_ACTION_DOWN: u8 = 0;
pub const TOUCH_ACTION_MOVE: u8 = 1;
pub const TOUCH_ACTION_UP: u8 = 2;
pub const TOUCH_ACTION_CANCEL: u8 = 3;

pub const DEVICE_ACTION_BACK: u8 = 1;
pub const DEVICE_ACTION_HOME: u8 = 2;
pub const DEVICE_ACTION_RECENTS: u8 = 3;
pub const DEVICE_ACTION_NOTIFICATIONS: u8 = 4;
pub const DEVICE_ACTION_QUICK_SETTINGS: u8 = 5;
pub const DEVICE_ACTION_POWER: u8 = 6;
pub const DEVICE_ACTION_VOLUME_UP: u8 = 7;
pub const DEVICE_ACTION_VOLUME_DOWN: u8 = 8;
pub const DEVICE_ACTION_ROTATE: u8 = 9;
pub const DEVICE_ACTION_LOCK_SCREEN: u8 = 10;
pub const DEVICE_ACTION_APP_SWITCH: u8 = 11;
pub const DEVICE_ACTION_MAX: u8 = DEVICE_ACTION_APP_SWITCH;

pub const INPUT_MAGIC: [u8; 4] = *b"TIN1";
pub const INPUT_PROTO: u8 = 1;
pub const INPUT_BATCH_MAX: usize = 64;
pub const INPUT_SEQ_WINDOW: u64 = 65_536;
/// Most recent applied events `MemorySink` retains, so a long-lived client
/// cannot grow the trace (or its per-frame clone) without bound.
pub const INPUT_SINK_TRACE_MAX: usize = 256;

pub const BTN_LEFT: u8 = 1;
pub const BTN_RIGHT: u8 = 2;
pub const BTN_MIDDLE: u8 = 4;
pub const BTN_X1: u8 = 8;
pub const BTN_X2: u8 = 16;

pub const KEY_DOWN: u8 = 1;
pub const KEY_UP: u8 = 0;
pub const BUTTON_DOWN: u8 = 1;
pub const BUTTON_UP: u8 = 0;

/// Logical screen in hundredths of a percent (0..=10000). Avoids float on
/// the wire. v0.2.47: raised from 1000 — one legacy unit spanned 1.47 pt on
/// a 1470-wide Mac, so a steady hand landed as uneven 0/1/2 pt cursor steps
/// (production stutter 2026-11-14). 10000 keeps every peer pixel addressable
/// up to 10K-wide screens.
pub const SCREEN_UNITS: i32 = 10_000;

/// Resolution of the original `TYPE_INPUT_MOVE` frame. Peers that do not
/// advertise [`input_units_cap`] only understand this grid; see
/// [`legacy_compat_frame`].
pub const LEGACY_SCREEN_UNITS: i32 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Enter,
    Leave,
    Move {
        x: i32,
        y: i32,
    },
    Button {
        mask: u8,
        down: bool,
    },
    Wheel {
        dx: i16,
        dy: i16,
    },
    Key {
        code: u16,
        down: bool,
        mods: u8,
    },
    ClipHint,
    Unicode {
        codepoint: u32,
    },
    Touch {
        pointer_id: u8,
        action: u8,
        x: i32,
        y: i32,
        pressure: u16,
    },
    DeviceAction {
        action: u8,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEvent {
    pub seq: u64,
    pub kind: InputKind,
}

impl InputEvent {
    pub fn enter(seq: u64) -> Self {
        Self {
            seq,
            kind: InputKind::Enter,
        }
    }

    pub fn leave(seq: u64) -> Self {
        Self {
            seq,
            kind: InputKind::Leave,
        }
    }

    pub fn move_to(seq: u64, x: i32, y: i32) -> Self {
        Self {
            seq,
            kind: InputKind::Move { x, y },
        }
    }

    pub fn button(seq: u64, mask: u8, down: bool) -> Self {
        Self {
            seq,
            kind: InputKind::Button { mask, down },
        }
    }

    pub fn wheel(seq: u64, dx: i16, dy: i16) -> Self {
        Self {
            seq,
            kind: InputKind::Wheel { dx, dy },
        }
    }

    pub fn key(seq: u64, code: u16, down: bool, mods: u8) -> Self {
        Self {
            seq,
            kind: InputKind::Key { code, down, mods },
        }
    }

    pub fn clip_hint(seq: u64) -> Self {
        Self {
            seq,
            kind: InputKind::ClipHint,
        }
    }

    pub fn unicode(seq: u64, codepoint: u32) -> Self {
        Self {
            seq,
            kind: InputKind::Unicode { codepoint },
        }
    }

    pub fn touch(seq: u64, pointer_id: u8, action: u8, x: i32, y: i32, pressure: u16) -> Self {
        Self {
            seq,
            kind: InputKind::Touch {
                pointer_id,
                action,
                x,
                y,
                pressure,
            },
        }
    }

    pub fn device_action(seq: u64, action: u8) -> Self {
        Self {
            seq,
            kind: InputKind::DeviceAction { action },
        }
    }

    fn type_id(&self) -> u16 {
        match self.kind {
            InputKind::Enter => TYPE_INPUT_ENTER,
            InputKind::Leave => TYPE_INPUT_LEAVE,
            InputKind::Move { .. } => TYPE_INPUT_MOVE_FINE,
            InputKind::Button { .. } => TYPE_INPUT_BUTTON,
            InputKind::Wheel { .. } => TYPE_INPUT_WHEEL,
            InputKind::Key { .. } => TYPE_INPUT_KEY,
            InputKind::ClipHint => TYPE_INPUT_CLIP_HINT,
            InputKind::Unicode { .. } => TYPE_INPUT_UNICODE,
            InputKind::Touch { .. } => TYPE_INPUT_TOUCH,
            InputKind::DeviceAction { .. } => TYPE_INPUT_DEVICE_ACTION,
        }
    }

    pub fn encode_payload(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32);
        out.extend_from_slice(&INPUT_MAGIC);
        out.push(INPUT_PROTO);
        out.extend_from_slice(&self.seq.to_be_bytes());
        match self.kind {
            InputKind::Enter | InputKind::Leave | InputKind::ClipHint => {}
            InputKind::Move { x, y } => {
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            InputKind::Button { mask, down } => {
                out.push(mask);
                out.push(if down { BUTTON_DOWN } else { BUTTON_UP });
            }
            InputKind::Wheel { dx, dy } => {
                out.extend_from_slice(&dx.to_be_bytes());
                out.extend_from_slice(&dy.to_be_bytes());
            }
            InputKind::Key { code, down, mods } => {
                out.extend_from_slice(&code.to_be_bytes());
                out.push(if down { KEY_DOWN } else { KEY_UP });
                out.push(mods);
            }
            InputKind::Unicode { codepoint } => {
                out.extend_from_slice(&codepoint.to_be_bytes());
            }
            InputKind::Touch {
                pointer_id,
                action,
                x,
                y,
                pressure,
            } => {
                out.push(pointer_id);
                out.push(action);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
                out.extend_from_slice(&pressure.to_be_bytes());
            }
            InputKind::DeviceAction { action } => {
                out.push(action);
            }
        }
        out
    }

    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        let payload = self.encode_payload();
        if payload.len() > INNER_PAYLOAD_MAX {
            return Err(CoreError::PayloadTooLarge);
        }
        let flags = match self.kind {
            InputKind::Unicode { .. }
            | InputKind::Touch { .. }
            | InputKind::DeviceAction { .. } => 0,
            _ => FLAG_MUST_UNDERSTAND,
        };
        Ok(InnerFrame {
            ty: self.type_id(),
            flags,
            msg_id: 0,
            payload,
        })
    }

    pub fn from_frame(frame: &InnerFrame) -> Result<Self, CoreError> {
        decode_event(frame.ty, &frame.payload)
    }
}

/// Rescale a wire coordinate between grids, rounding to nearest.
fn rescale_units(v: i32, from: i32, to: i32) -> i32 {
    ((v.clamp(0, from) as i64 * to as i64 + from as i64 / 2) / from as i64) as i32
}

/// Downgrade a fine `TYPE_INPUT_MOVE_FINE` frame to the legacy 0..=1000
/// `TYPE_INPUT_MOVE` for a peer that does not advertise
/// [`input_units_cap`]. Every other frame passes through untouched.
pub fn legacy_compat_frame(frame: InnerFrame) -> InnerFrame {
    if frame.ty != TYPE_INPUT_MOVE_FINE {
        return frame;
    }
    match decode_event(frame.ty, &frame.payload) {
        Ok(InputEvent {
            seq,
            kind: InputKind::Move { x, y },
        }) => {
            let mut payload = frame.payload;
            payload.truncate(13);
            payload.extend_from_slice(
                &rescale_units(x, SCREEN_UNITS, LEGACY_SCREEN_UNITS).to_be_bytes(),
            );
            payload.extend_from_slice(
                &rescale_units(y, SCREEN_UNITS, LEGACY_SCREEN_UNITS).to_be_bytes(),
            );
            debug_assert_eq!(payload[5..13], seq.to_be_bytes());
            InnerFrame {
                ty: TYPE_INPUT_MOVE,
                flags: frame.flags,
                msg_id: frame.msg_id,
                payload,
            }
        }
        _ => frame,
    }
}

/// Capability token a node advertises when it decodes
/// `TYPE_INPUT_MOVE_FINE` (wire grid = [`SCREEN_UNITS`]).
pub fn input_units_cap() -> String {
    format!("inputunits={SCREEN_UNITS}")
}

pub fn is_input_type(ty: u16) -> bool {
    matches!(
        ty,
        TYPE_INPUT_ENTER
            | TYPE_INPUT_LEAVE
            | TYPE_INPUT_MOVE
            | TYPE_INPUT_MOVE_FINE
            | TYPE_INPUT_BUTTON
            | TYPE_INPUT_WHEEL
            | TYPE_INPUT_KEY
            | TYPE_INPUT_CLIP_HINT
            | TYPE_INPUT_UNICODE
            | TYPE_INPUT_TOUCH
            | TYPE_INPUT_DEVICE_ACTION
    )
}

fn decode_event(ty: u16, payload: &[u8]) -> Result<InputEvent, CoreError> {
    if payload.len() < 13 {
        return Err(CoreError::TruncatedFrame);
    }
    if payload[0..4] != INPUT_MAGIC {
        return Err(CoreError::InputFrame);
    }
    if payload[4] != INPUT_PROTO {
        return Err(CoreError::UnsupportedProto);
    }
    let seq = u64::from_be_bytes(
        payload[5..13]
            .try_into()
            .map_err(|_| CoreError::TruncatedFrame)?,
    );
    let rest = &payload[13..];
    let kind = match ty {
        TYPE_INPUT_ENTER => {
            if !rest.is_empty() {
                return Err(CoreError::InputFrame);
            }
            InputKind::Enter
        }
        TYPE_INPUT_LEAVE => {
            if !rest.is_empty() {
                return Err(CoreError::InputFrame);
            }
            InputKind::Leave
        }
        TYPE_INPUT_CLIP_HINT => {
            if !rest.is_empty() {
                return Err(CoreError::InputFrame);
            }
            InputKind::ClipHint
        }
        TYPE_INPUT_MOVE | TYPE_INPUT_MOVE_FINE => {
            if rest.len() != 8 {
                return Err(CoreError::TruncatedFrame);
            }
            let x = i32::from_be_bytes(rest[0..4].try_into().unwrap());
            let y = i32::from_be_bytes(rest[4..8].try_into().unwrap());
            let grid = if ty == TYPE_INPUT_MOVE {
                LEGACY_SCREEN_UNITS
            } else {
                SCREEN_UNITS
            };
            if !(0..=grid).contains(&x) || !(0..=grid).contains(&y) {
                return Err(CoreError::InputFrame);
            }
            if ty == TYPE_INPUT_MOVE {
                InputKind::Move {
                    x: rescale_units(x, LEGACY_SCREEN_UNITS, SCREEN_UNITS),
                    y: rescale_units(y, LEGACY_SCREEN_UNITS, SCREEN_UNITS),
                }
            } else {
                InputKind::Move { x, y }
            }
        }
        TYPE_INPUT_BUTTON => {
            if rest.len() != 2 {
                return Err(CoreError::TruncatedFrame);
            }
            InputKind::Button {
                mask: rest[0],
                down: rest[1] == BUTTON_DOWN,
            }
        }
        TYPE_INPUT_WHEEL => {
            if rest.len() != 4 {
                return Err(CoreError::TruncatedFrame);
            }
            InputKind::Wheel {
                dx: i16::from_be_bytes(rest[0..2].try_into().unwrap()),
                dy: i16::from_be_bytes(rest[2..4].try_into().unwrap()),
            }
        }
        TYPE_INPUT_KEY => {
            if rest.len() != 4 {
                return Err(CoreError::TruncatedFrame);
            }
            InputKind::Key {
                code: u16::from_be_bytes(rest[0..2].try_into().unwrap()),
                down: rest[2] == KEY_DOWN,
                mods: rest[3],
            }
        }
        TYPE_INPUT_UNICODE => {
            if rest.len() != 4 {
                return Err(CoreError::TruncatedFrame);
            }
            let codepoint = u32::from_be_bytes(rest[0..4].try_into().unwrap());
            if codepoint == 0 || char::from_u32(codepoint).is_none() {
                return Err(CoreError::InputFrame);
            }
            InputKind::Unicode { codepoint }
        }
        TYPE_INPUT_TOUCH => {
            if rest.len() != 12 {
                return Err(CoreError::TruncatedFrame);
            }
            let pointer_id = rest[0];
            let action = rest[1];
            let x = i32::from_be_bytes(rest[2..6].try_into().unwrap());
            let y = i32::from_be_bytes(rest[6..10].try_into().unwrap());
            let pressure = u16::from_be_bytes(rest[10..12].try_into().unwrap());
            if action > TOUCH_ACTION_CANCEL
                || !(0..=SCREEN_UNITS).contains(&x)
                || !(0..=SCREEN_UNITS).contains(&y)
            {
                return Err(CoreError::InputFrame);
            }
            InputKind::Touch {
                pointer_id,
                action,
                x,
                y,
                pressure,
            }
        }
        TYPE_INPUT_DEVICE_ACTION => {
            if rest.len() != 1 {
                return Err(CoreError::TruncatedFrame);
            }
            let action = rest[0];
            if !(1..=DEVICE_ACTION_MAX).contains(&action) {
                return Err(CoreError::InputFrame);
            }
            InputKind::DeviceAction { action }
        }
        _ => return Err(CoreError::InputFrame),
    };
    Ok(InputEvent { seq, kind })
}

/// Where the logical cursor currently lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorSeat {
    Local,
    Remote,
}

/// Edge a cursor can leave through (supports 4-direction spatial arrangement like Deskflow).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl ScreenEdge {
    pub const ALL: [ScreenEdge; 4] = [
        ScreenEdge::Left,
        ScreenEdge::Right,
        ScreenEdge::Top,
        ScreenEdge::Bottom,
    ];

    /// Bitmask bit representing this edge in remote exit-edge sets.
    pub const fn bit(self) -> u8 {
        match self {
            ScreenEdge::Left => 1 << 0,
            ScreenEdge::Right => 1 << 1,
            ScreenEdge::Top => 1 << 2,
            ScreenEdge::Bottom => 1 << 3,
        }
    }

    /// Array index `0..=3` matching `Self::ALL`.
    pub const fn index(self) -> usize {
        match self {
            ScreenEdge::Left => 0,
            ScreenEdge::Right => 1,
            ScreenEdge::Top => 2,
            ScreenEdge::Bottom => 3,
        }
    }

    /// Returns the geometrically opposing edge.
    pub fn opposite(&self) -> Self {
        match self {
            ScreenEdge::Left => ScreenEdge::Right,
            ScreenEdge::Right => ScreenEdge::Left,
            ScreenEdge::Top => ScreenEdge::Bottom,
            ScreenEdge::Bottom => ScreenEdge::Top,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ScreenEdge::Left => "left",
            ScreenEdge::Right => "right",
            ScreenEdge::Top => "top",
            ScreenEdge::Bottom => "bottom",
        }
    }
}

impl fmt::Display for ScreenEdge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl FromStr for ScreenEdge {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => Ok(ScreenEdge::Left),
            "right" => Ok(ScreenEdge::Right),
            "top" | "up" => Ok(ScreenEdge::Top),
            "bottom" | "down" => Ok(ScreenEdge::Bottom),
            _ => Err(CoreError::Json(format!("invalid screen edge '{s}'"))),
        }
    }
}

impl From<crate::topology::DisplayEdge> for ScreenEdge {
    fn from(d: crate::topology::DisplayEdge) -> Self {
        match d {
            crate::topology::DisplayEdge::Left => ScreenEdge::Left,
            crate::topology::DisplayEdge::Right => ScreenEdge::Right,
            crate::topology::DisplayEdge::Top => ScreenEdge::Top,
            crate::topology::DisplayEdge::Bottom => ScreenEdge::Bottom,
        }
    }
}

impl From<ScreenEdge> for crate::topology::DisplayEdge {
    fn from(s: ScreenEdge) -> Self {
        match s {
            ScreenEdge::Left => crate::topology::DisplayEdge::Left,
            ScreenEdge::Right => crate::topology::DisplayEdge::Right,
            ScreenEdge::Top => crate::topology::DisplayEdge::Top,
            ScreenEdge::Bottom => crate::topology::DisplayEdge::Bottom,
        }
    }
}

pub trait InputSink: Send + Sync {
    fn move_abs(&mut self, x: i32, y: i32);
    fn button(&mut self, mask: u8, down: bool);
    fn wheel(&mut self, dx: i16, dy: i16);
    fn key(&mut self, code: u16, down: bool, mods: u8);
    fn unicode(&mut self, _codepoint: u32) {}
    fn touch(&mut self, _pointer_id: u8, _action: u8, _x: i32, _y: i32, _pressure: u16) {}
    fn device_action(&mut self, _action: u8) {}
    fn set_target_monitor_rect(&mut self, _rect: Option<(i32, i32, u32, u32)>) {}
}

/// In-memory sink for tests. Never talks to the OS.
#[derive(Debug, Default, Clone)]
pub struct MemorySink {
    pub cursor: (i32, i32),
    pub buttons: u8,
    pub keys_down: Vec<u16>,
    pub unicode_chars: Vec<u32>,
    pub target_monitor_rect: Option<(i32, i32, u32, u32)>,
    pub applied: VecDeque<InputKind>,
}

impl MemorySink {
    fn record(&mut self, kind: InputKind) {
        if self.applied.len() >= INPUT_SINK_TRACE_MAX {
            self.applied.pop_front();
        }
        self.applied.push_back(kind);
    }

    /// Mirror scalar sink state + append a single applied entry without cloning
    /// the entire 256-entry `applied` ring buffer.
    pub fn sync_from_kind(
        &mut self,
        cursor: (i32, i32),
        buttons: u8,
        keys_down: &[u16],
        kind: InputKind,
    ) {
        self.cursor = cursor;
        self.buttons = buttons;
        if self.keys_down != keys_down {
            self.keys_down.clear();
            self.keys_down.extend_from_slice(keys_down);
        }
        self.record(kind);
    }
}

impl InputSink for MemorySink {
    fn move_abs(&mut self, x: i32, y: i32) {
        self.cursor = (x, y);
        self.record(InputKind::Move { x, y });
    }

    fn button(&mut self, mask: u8, down: bool) {
        if down {
            self.buttons |= mask;
        } else {
            self.buttons &= !mask;
        }
        self.record(InputKind::Button { mask, down });
    }

    fn wheel(&mut self, dx: i16, dy: i16) {
        self.record(InputKind::Wheel { dx, dy });
    }

    fn key(&mut self, code: u16, down: bool, mods: u8) {
        if down {
            if !self.keys_down.contains(&code) {
                self.keys_down.push(code);
            }
        } else {
            self.keys_down.retain(|c| *c != code);
        }
        self.record(InputKind::Key { code, down, mods });
    }

    fn unicode(&mut self, codepoint: u32) {
        if self.unicode_chars.len() >= INPUT_SINK_TRACE_MAX {
            self.unicode_chars.remove(0);
        }
        self.unicode_chars.push(codepoint);
        self.record(InputKind::Unicode { codepoint });
    }

    fn touch(&mut self, pointer_id: u8, action: u8, x: i32, y: i32, pressure: u16) {
        self.cursor = (x, y);
        self.record(InputKind::Touch {
            pointer_id,
            action,
            x,
            y,
            pressure,
        });
    }

    fn device_action(&mut self, action: u8) {
        self.record(InputKind::DeviceAction { action });
    }

    fn set_target_monitor_rect(&mut self, rect: Option<(i32, i32, u32, u32)>) {
        self.target_monitor_rect = rect;
    }
}

/// Evidence of the last sustained-push return to the local seat (v0.2.38):
/// lets a production bounce be attributed from the log alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReturnDiag {
    /// Milliseconds between the crossing into Remote and the return.
    pub elapsed_ms: u64,
    /// Deepest interior travel (0..=1000 units) away from the shared edge
    /// during the stint.
    pub peak_depth: i32,
    /// Accumulated push (local px) beyond the shared edge that returned.
    pub push: i32,
    /// Threshold (local px) in force at the moment of the return.
    pub required_push: i32,
    /// v0.2.39 stroke balance: raw local px moved away from the shared
    /// edge (into the remote screen) during the stint.
    pub away_px: i32,
    /// Raw local px moved toward the shared edge during the stint.
    pub toward_px: i32,
    /// Motion events the stint consumed (excluding the crossing event).
    pub events: u32,
    /// Largest single-event toward-edge delta (raw local px).
    pub max_toward: i32,
}

/// Server-side capture: local cursor, detect edge leave, encode outbound events.
pub struct InputServer {
    width: i32,
    height: i32,
    x: i32,
    y: i32,
    rem_x: i32,
    rem_y: i32,
    seat: CursorSeat,
    edge: ScreenEdge,
    last_crossed_edge: ScreenEdge,
    remote_entry_edge: ScreenEdge,
    remote_return_edges: u8,
    remote_hop_edges: u8,
    local_return_edge_for_remote: [Option<ScreenEdge>; 4],
    pending_remote_hop: Option<(ScreenEdge, i32, i32)>,
    far_push_edge: Option<ScreenEdge>,
    remote_interior: bool,
    buttons_down: u8,
    next_seq: u64,
    pending: VecDeque<InputEvent>,
    /// Speed-aware Top/Bottom redundancy band: start of the current quiet
    /// period inside the band (None while the cursor moves into the edge
    /// faster than `fast_push_delta_px` per event, or sits outside the
    /// band). A slow glide must stay quiet for `slow_dwell_ms` before the
    /// seat may flip; a fast push crosses immediately.
    tb_band_quiet_since: Option<std::time::Instant>,
    /// Active band settings (defaults from EdgeCrossingConfig; a 0 band
    /// disables the gate entirely, restoring the legacy instant cross).
    tb_band_px: u32,
    tb_slow_dwell_ms: u32,
    tb_fast_push_delta_px: u32,
    /// Fractional remainders of the remote-seat per-event delta
    /// normalization (units of `delta * SCREEN_UNITS / dimension`).
    /// Without these, integer truncation makes the remote displacement
    /// depend on how the same physical gesture is chunked into events:
    /// small deltas were forced to ±1 (over-moving) while larger ones
    /// repeatedly dropped the fraction (under-moving). Kept in i64 so
    /// `delta * SCREEN_UNITS` never overflows i32 for any real delta.
    rem_frac_x: i64,
    rem_frac_y: i64,
    /// Sustained-push switch-back accumulator (raw px contributed toward the
    /// shared edge while the remote cursor sits saturated on it). Replaces
    /// the old per-event `|delta| > 4` flick gate, which at real report
    /// rates (125-1000 Hz, 1-3 px per event) demanded a >2000 px/s jerk and
    /// stranded both nodes in Remote seat (production 2026-11-11).
    far_push_accum: i32,
    /// Last event that contributed to `far_push_accum`; pushes older than
    /// [`Self::FAR_PUSH_WINDOW`] no longer count.
    far_push_last: Option<std::time::Instant>,
    /// Entry return grace (v0.2.31): for this long after the seat crossed
    /// INTO Remote, the sustained-push return is suppressed and the push
    /// accumulator stays empty. Production 2026-11-13 22:28: with the
    /// entry placement parked ON the mac's top edge (menu bar zone) and
    /// only 20 units of interior hysteresis, the hand's residual push
    /// after the crossing accumulated 12 px within 600 ms and bounced the
    /// seat straight back 0.9-3.3 s after entry. Zero (the core default)
    /// keeps the legacy instant return; the node configures it from
    /// `EdgeCrossingConfig::entry_return_grace_ms`.
    entry_return_grace: std::time::Duration,
    /// Instant the seat last crossed into Remote (anchor of the grace).
    remote_entered_at: Option<std::time::Instant>,
    /// Peer screen size (px/pt) learnt from the tunnel accept (v0.2.32).
    /// When known, remote-seat deltas normalize by the REMOTE dimension so
    /// one local px moves one remote px/pt on both axes; `None` falls back
    /// to the local dimension (legacy: a 1920x1080 controller moved a
    /// 1470x956 mac cursor 0.77 / 0.89 pt per px, slow and anisotropic).
    remote_screen: Option<(i32, i32)>,
    /// Remote delta multiplier in percent (100 = 1:1 against the peer
    /// screen); clamped to `REMOTE_SPEED_PERCENT_RANGE`.
    remote_speed_percent: u32,
    /// True when the remote seat entered via explicit `force_remote_center`
    /// (ADR-138 Session mode): suppresses edge-crossing return/hop exits.
    session_mode: bool,
    /// Deepest interior travel of the current Remote stint (units).
    remote_peak_depth: i32,
    /// Stroke balance of the current Remote stint (see [`ReturnDiag`]).
    stint_away_px: i32,
    stint_toward_px: i32,
    stint_events: u32,
    stint_max_toward: i32,
    /// Evidence of the last sustained-push return (see [`ReturnDiag`]).
    last_return_diag: Option<ReturnDiag>,
}

impl InputServer {
    pub fn new(width: i32, height: i32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            width: w,
            height: h,
            x: w / 2,
            y: h / 2,
            rem_x: SCREEN_UNITS / 2,
            rem_y: SCREEN_UNITS / 2,
            seat: CursorSeat::Local,
            edge: ScreenEdge::Right,
            last_crossed_edge: ScreenEdge::Right,
            remote_entry_edge: ScreenEdge::Left,
            remote_return_edges: ScreenEdge::Left.bit(),
            remote_hop_edges: 0,
            local_return_edge_for_remote: [None; 4],
            pending_remote_hop: None,
            far_push_edge: None,
            remote_interior: false,
            buttons_down: 0,
            next_seq: 1,
            pending: VecDeque::with_capacity(INPUT_BATCH_MAX),
            tb_band_quiet_since: None,
            tb_band_px: 0,
            tb_slow_dwell_ms: 120,
            tb_fast_push_delta_px: 6,
            rem_frac_x: 0,
            rem_frac_y: 0,
            far_push_accum: 0,
            far_push_last: None,
            entry_return_grace: std::time::Duration::ZERO,
            remote_entered_at: None,
            remote_screen: None,
            remote_speed_percent: 100,
            session_mode: false,
            remote_peak_depth: 0,
            stint_away_px: 0,
            stint_toward_px: 0,
            stint_events: 0,
            stint_max_toward: 0,
            last_return_diag: None,
        }
    }

    /// Sustained push (raw px) at the shared edge required to switch back to
    /// the local seat. Mirrors the entry-side resistance so both directions
    /// feel symmetric.
    pub const FAR_PUSH_RETURN_PX: i32 = 12;
    /// Entry-time multiplier of `FAR_PUSH_RETURN_PX`: the return push
    /// required right after the crossing, decaying linearly to the base
    /// threshold over the entry return grace (v0.2.32).
    const ENTRY_RETURN_PUSH_MULTIPLIER: i32 = 10;
    /// A return push older than this no longer counts toward the threshold;
    /// a fresh deliberate push must re-accumulate.
    const FAR_PUSH_WINDOW: std::time::Duration = std::time::Duration::from_millis(600);
    /// Accepted `remote_speed_percent` range.
    pub const REMOTE_SPEED_PERCENT_RANGE: std::ops::RangeInclusive<u32> = 25..=400;

    /// Return push (raw px) required `elapsed` after the crossing into
    /// Remote with an entry return grace of `grace`: decays linearly from
    /// `ENTRY_RETURN_PUSH_MULTIPLIER x FAR_PUSH_RETURN_PX` at the crossing
    /// to `FAR_PUSH_RETURN_PX` when the grace ends; the base threshold
    /// applies with no grace or after it. Replaces the v0.2.31 hard cut,
    /// which blocked every return inside the grace and then let the hand's
    /// residual momentum bounce the seat the instant it expired.
    pub fn required_return_push_px(
        elapsed: std::time::Duration,
        grace: std::time::Duration,
    ) -> i32 {
        let base = Self::FAR_PUSH_RETURN_PX;
        if grace.is_zero() || elapsed >= grace {
            return base;
        }
        let extra = base * (Self::ENTRY_RETURN_PUSH_MULTIPLIER - 1);
        let decayed =
            (extra as i128 * elapsed.as_nanos() as i128 / grace.as_nanos() as i128) as i32;
        base + extra - decayed
    }

    /// Set (or clear with `None`) the peer screen size used to normalize
    /// remote-seat deltas (see the field doc). Changing the divisor resets
    /// the fraction carry, which is denominated in the old geometry.
    pub fn set_remote_screen(&mut self, screen: Option<(i32, i32)>) {
        let screen = screen.map(|(w, h)| (w.max(1), h.max(1)));
        if self.remote_screen != screen {
            self.remote_screen = screen;
            self.rem_frac_x = 0;
            self.rem_frac_y = 0;
        }
    }

    /// Remote delta multiplier in percent (100 = 1:1 against the peer
    /// screen); out-of-range values clamp, so the remote cursor can never
    /// freeze.
    pub fn set_remote_speed_percent(&mut self, percent: u32) {
        let percent = percent.clamp(
            *Self::REMOTE_SPEED_PERCENT_RANGE.start(),
            *Self::REMOTE_SPEED_PERCENT_RANGE.end(),
        );
        if self.remote_speed_percent != percent {
            self.remote_speed_percent = percent;
            self.rem_frac_x = 0;
            self.rem_frac_y = 0;
        }
    }

    /// Peer screen size currently used for remote-seat normalization.
    pub fn remote_screen(&self) -> Option<(i32, i32)> {
        self.remote_screen
    }

    /// Effective (clamped) remote speed percent.
    pub fn remote_speed_percent(&self) -> u32 {
        self.remote_speed_percent
    }

    /// Normalization divisors for remote-seat deltas: `(dim * 100)` of the
    /// peer screen when known, else of the local screen (legacy).
    fn remote_delta_divisors(&self) -> (i64, i64) {
        let (w, h) = self
            .remote_screen
            .unwrap_or((self.width.max(1), self.height.max(1)));
        (w as i64 * 100, h as i64 * 100)
    }

    pub fn seat(&self) -> CursorSeat {
        self.seat
    }

    pub fn edge(&self) -> ScreenEdge {
        self.edge
    }

    pub fn set_edge(&mut self, edge: ScreenEdge) {
        self.edge = edge;
    }

    /// Configure the entry return grace (see the field doc). `ZERO`
    /// disables it (legacy instant return).
    pub fn set_entry_return_grace(&mut self, grace: std::time::Duration) {
        self.entry_return_grace = grace;
    }

    /// Return push (raw px) required at `now`, given the entry return
    /// ramp since the last crossing into Remote (base threshold when no
    /// crossing is recorded).
    /// Evidence of the last sustained-push return to the local seat.
    fn reset_stint_balance(&mut self) {
        self.stint_away_px = 0;
        self.stint_toward_px = 0;
        self.stint_events = 0;
        self.stint_max_toward = 0;
    }

    pub fn last_return_diag(&self) -> Option<ReturnDiag> {
        self.last_return_diag
    }

    fn current_return_push_px(&self, now: std::time::Instant) -> i32 {
        self.remote_entered_at
            .map(|t| Self::required_return_push_px(now.duration_since(t), self.entry_return_grace))
            .unwrap_or(Self::FAR_PUSH_RETURN_PX)
    }

    /// Configure the speed-aware Top/Bottom redundancy band (see
    /// [`EdgeCrossingConfig`]). `band_px == 0` disables the gate (legacy
    /// instant cross on every edge).
    pub fn set_tb_redundancy_band(
        &mut self,
        band_px: u32,
        slow_dwell_ms: u32,
        fast_push_delta_px: u32,
    ) {
        let slow_dwell_ms = slow_dwell_ms.max(1);
        let fast_push_delta_px = fast_push_delta_px.max(1);
        // Idempotent when unchanged: callers mirror persisted config on every
        // mouse event, and resetting the dwell timestamp here would make the
        // slow-glide gate unreachable (the dwell could never accumulate).
        if self.tb_band_px == band_px
            && self.tb_slow_dwell_ms == slow_dwell_ms
            && self.tb_fast_push_delta_px == fast_push_delta_px
        {
            return;
        }
        self.tb_band_px = band_px;
        self.tb_slow_dwell_ms = slow_dwell_ms;
        self.tb_fast_push_delta_px = fast_push_delta_px;
        self.tb_band_quiet_since = None;
    }

    pub fn last_crossed_edge(&self) -> ScreenEdge {
        self.last_crossed_edge
    }

    pub fn note_button(&mut self, mask: u8, down: bool) {
        if down {
            self.buttons_down |= mask;
        } else {
            self.buttons_down &= !mask;
        }
    }

    pub fn buttons_down(&self) -> u8 {
        self.buttons_down
    }

    /// Drop a STALE Remote seat before establishing a new controller session.
    ///
    /// A takeover demotes this node while its engine still sits in Remote
    /// from the previous controller stint. If a later re-attach finds the
    /// seat Remote, `resume_remote` replays the old rem coordinates onto the
    /// target and — worse — the fresh edge-crossing arm never fires again
    /// (it requires seat Local), so the cursor keeps drifting from the stale
    /// spot instead of entering proportionally at the shared edge.
    /// Production symptom: after auto-reverse, the cursor emerged mid-screen
    /// on the target instead of at the mapped entry.
    ///
    /// Unlike `force_local`, nothing is pushed and nothing warps: the
    /// hook-observed x/y are kept so the next physical edge push crosses
    /// fresh with a proportional rem.
    pub fn clear_stale_remote(&mut self) {
        self.session_mode = false;
        if self.seat == CursorSeat::Remote {
            self.seat = CursorSeat::Local;
            self.remote_interior = false;
            self.buttons_down = 0;
            self.rem_frac_x = 0;
            self.rem_frac_y = 0;
            self.far_push_accum = 0;
            self.far_push_last = None;
            self.far_push_edge = None;
            self.remote_hop_edges = 0;
            self.pending_remote_hop = None;
            self.pending.clear();
        }
    }

    /// Forcefully disarm remote roaming and restore the cursor seat to Local.
    pub fn force_local(&mut self) {
        self.session_mode = false;
        self.buttons_down = 0;
        if self.seat == CursorSeat::Remote {
            self.seat = CursorSeat::Local;
            self.remote_interior = false;
            self.rem_frac_x = 0;
            self.rem_frac_y = 0;
            self.far_push_accum = 0;
            self.far_push_last = None;
            self.far_push_edge = None;
            self.remote_hop_edges = 0;
            self.pending_remote_hop = None;
            self.push(InputKind::Leave);
            // Park on the crossed edge, but map the free axis back from the
            // last remote position so an emergency return lands at the
            // screen location matching where the cursor was on the target
            // (Deskflow semantics), not wherever the parked hook last saw.
            match self.last_crossed_edge {
                ScreenEdge::Right => {
                    self.x = self.width.saturating_sub(17).max(0);
                    self.y = self.denorm_y(self.rem_y);
                }
                ScreenEdge::Left => {
                    self.x = 16.min(self.width.saturating_sub(1));
                    self.y = self.denorm_y(self.rem_y);
                }
                ScreenEdge::Top => {
                    // v0.2.26: dock OUTSIDE the Top/Bottom redundancy band.
                    // The old y=16 sat inside the 24px band, where the
                    // band gate's slow-dwell path (quiet >= slow_dwell_ms,
                    // trivially true when nobody touches the mouse) turned
                    // any residual dy<=0 event — e.g. a warp echo that
                    // missed the echo gate — into an immediate re-crossing
                    // (production: ghost-controller bounce loop, rescue ->
                    // pre-arm -> crossing every ~13s while the target's
                    // physical mouse was silently swallowed).
                    self.y = self.band_safe_dock_y();
                    self.x = self.denorm_x(self.rem_x);
                }
                ScreenEdge::Bottom => {
                    self.y = self
                        .height
                        .saturating_sub(1)
                        .saturating_sub(self.band_safe_dock_y());
                    self.x = self.denorm_x(self.rem_x);
                }
            }
        }
    }

    /// Vertical dock offset that keeps a Top/Bottom park clear of the
    /// redundancy band: `band_px + 24` (24px of margin above the band so
    /// an OS clamp or a stray 1-2px event cannot fall back inside).
    fn band_safe_dock_y(&self) -> i32 {
        let band = self.tb_band_px as i32;
        (band.max(24) + 24).min(self.height.saturating_sub(1))
    }

    /// Change the logical screen without resetting `seq`.
    pub fn resize(&mut self, width: i32, height: i32) {
        let w = width.max(1);
        let h = height.max(1);
        if self.width == w && self.height == h {
            return;
        }
        self.width = w;
        self.height = h;
        // The accumulator is denominated in `delta * SCREEN_UNITS /
        // dimension`; only invalidate it when falling back to local dimensions.
        if self.remote_screen.is_none() {
            self.rem_frac_x = 0;
            self.rem_frac_y = 0;
        }
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn note_seq(&mut self, seq: u64) {
        if seq >= self.next_seq {
            self.next_seq = seq.saturating_add(1);
        }
    }

    pub fn local_pos(&self) -> (i32, i32) {
        (self.x, self.y)
    }

    pub fn set_local_pos(&mut self, x: i32, y: i32) {
        self.x = x.clamp(0, self.width.saturating_sub(1));
        self.y = y.clamp(0, self.height.saturating_sub(1));
    }

    pub fn remote_pos(&self) -> (i32, i32) {
        (self.rem_x, self.rem_y)
    }

    /// Prepare resume events if re-attaching while cursor was already in remote seat.
    pub fn resume_remote(&mut self) {
        if self.seat == CursorSeat::Remote {
            self.push(InputKind::Enter);
            self.push(InputKind::Move {
                x: self.rem_x,
                y: self.rem_y,
            });
        }
    }

    /// ADR-138 remote session: promote to Remote seat and emit a single
    /// permanent `[Enter, Move{center}]` pair. Session mode has no boundary
    /// semantics — the controller's session-window mapping owns every
    /// subsequent Move coordinate. Unconditional (unlike `resume_remote`):
    /// the caller has already validated the transition.
    pub fn force_remote_center(&mut self) {
        self.seat = CursorSeat::Remote;
        self.session_mode = true;
        self.remote_entered_at = Some(std::time::Instant::now());
        self.remote_interior = false;
        self.buttons_down = 0;
        self.remote_entry_edge = self.last_crossed_edge.opposite();
        self.remote_return_edges = self.remote_entry_edge.bit();
        self.remote_hop_edges = 0;
        self.local_return_edge_for_remote = [None; 4];
        self.pending_remote_hop = None;
        self.far_push_edge = None;
        // §171-D: mirror the emitted center into the engine's remote
        // coordinate. The engine tracks `rem_x/rem_y` as the source of
        // truth for `force_local` / boundary remaps; leaving them at the
        // pre-promotion values made the first post-takeover local-return
        // compute from a cursor position the viewer never showed.
        self.rem_x = SCREEN_UNITS / 2;
        self.rem_y = SCREEN_UNITS / 2;
        self.pending.clear();
        self.push(InputKind::Enter);
        self.push(InputKind::Move {
            x: SCREEN_UNITS / 2,
            y: SCREEN_UNITS / 2,
        });
    }

    /// Mirror an absolute remote pointer position (e.g. from an embedded
    /// remote-desktop canvas) into `rem_x`/`rem_y` so subsequent
    /// `refresh_remote_session()` calls re-enter at the real cursor position
    /// instead of snapping back to screen center.
    pub fn set_remote_position(&mut self, x: i32, y: i32) {
        self.rem_x = x.clamp(0, SCREEN_UNITS);
        self.rem_y = y.clamp(0, SCREEN_UNITS);
    }

    /// Re-assert the remote session after a policy change that alters how
    /// key events are interpreted (e.g. keymap profile switch). The client
    /// flushes every held key/button on `Leave` (`release_all_inputs`), then
    /// re-enters at the current cursor position, so a modifier held across
    /// the switch cannot end up stuck under the old mapping. Seat stays
    /// `Remote` and the seq keeps increasing.
    pub fn refresh_remote_session(&mut self) {
        if self.seat == CursorSeat::Remote {
            self.push(InputKind::Leave);
            self.push(InputKind::Enter);
            self.push(InputKind::Move {
                x: self.rem_x,
                y: self.rem_y,
            });
        }
    }

    /// Configure the remote screen's return-to-local and multi-hop exit edges
    /// for the active remote seat.
    pub fn set_remote_topology_edges(
        &mut self,
        entry_edge: Option<ScreenEdge>,
        return_mask: u8,
        hop_mask: u8,
        local_return_edges: [Option<ScreenEdge>; 4],
    ) {
        if self.session_mode {
            return;
        }
        if let Some(entry) = entry_edge {
            self.remote_entry_edge = entry;
        }
        self.remote_return_edges =
            if return_mask == 0 && (hop_mask & self.remote_entry_edge.bit() == 0) {
                self.remote_entry_edge.bit()
            } else {
                return_mask
            };
        self.remote_hop_edges = hop_mask & !self.remote_return_edges;
        self.local_return_edge_for_remote = local_return_edges;
    }

    /// Update the tracked normalized cursor position on the active remote
    /// screen (used when initial crossing computes exact offset entry).
    pub fn set_remote_pos(&mut self, rem_x: i32, rem_y: i32) {
        self.rem_x = rem_x.clamp(0, SCREEN_UNITS);
        self.rem_y = rem_y.clamp(0, SCREEN_UNITS);
        self.rem_frac_x = 0;
        self.rem_frac_y = 0;
    }

    /// Rewrite the normalized coordinate of the queued `Enter` + `Move` batch
    /// and update `rem_x`/`rem_y` when neighbor offset or orthogonal edge
    /// mapping refines the initial crossing entry.
    pub fn replace_pending_enter_move(&mut self, rem_x: i32, rem_y: i32) {
        self.set_remote_pos(rem_x, rem_y);
        for ev in self.pending.iter_mut().rev() {
            if let InputKind::Move { x, y } = &mut ev.kind {
                *x = self.rem_x;
                *y = self.rem_y;
                break;
            }
        }
    }

    /// Take the pending remote-to-remote hop emitted by `local_move_delta`:
    /// `(exit_edge_on_current_remote, exit_rem_x, exit_rem_y)`.
    pub fn take_remote_hop(&mut self) -> Option<(ScreenEdge, i32, i32)> {
        self.pending_remote_hop.take()
    }

    /// Transition an active `Remote` controller stint directly onto the next
    /// remote screen in a multi-hop topology without dropping to `Local`.
    #[allow(clippy::too_many_arguments)]
    pub fn enter_remote_hop(
        &mut self,
        entry_edge: ScreenEdge,
        entry_rem_x: i32,
        entry_rem_y: i32,
        remote_screen: Option<(i32, i32)>,
        return_mask: u8,
        hop_mask: u8,
        local_return_edges: [Option<ScreenEdge>; 4],
    ) {
        self.seat = CursorSeat::Remote;
        self.session_mode = false;
        self.remote_entered_at = Some(std::time::Instant::now());
        self.remote_peak_depth = 0;
        self.reset_stint_balance();
        self.remote_interior = false;
        self.far_push_accum = 0;
        self.far_push_last = None;
        self.far_push_edge = None;
        self.pending_remote_hop = None;
        self.set_remote_screen(remote_screen);
        self.set_remote_topology_edges(Some(entry_edge), return_mask, hop_mask, local_return_edges);
        self.set_remote_pos(entry_rem_x, entry_rem_y);
        // Leave released non-drag buttons on peer_b (and native drag rides its
        // own drag-source helper on peer_c), so clear held buttons on hop.
        self.buttons_down = 0;
        self.pending.clear();
        self.push(InputKind::Enter);
        self.push(InputKind::Move {
            x: self.rem_x,
            y: self.rem_y,
        });
    }

    /// Direct hotkey jump to the center of a target peer screen while preserving
    /// full edge roaming (unlike `force_remote_center` which locks `session_mode`).
    pub fn enter_remote_center_roaming(
        &mut self,
        entry_edge: ScreenEdge,
        remote_screen: Option<(i32, i32)>,
        return_mask: u8,
        hop_mask: u8,
        local_return_edges: [Option<ScreenEdge>; 4],
    ) {
        self.enter_remote_hop(
            entry_edge,
            SCREEN_UNITS / 2,
            SCREEN_UNITS / 2,
            remote_screen,
            return_mask,
            hop_mask,
            local_return_edges,
        );
        // Center placement is already deep in the interior away from any edge.
        self.remote_interior = true;
    }

    /// Measure raw push delta, boundary contact, and pre/post interior depth
    /// against `edge` in remote `0..=SCREEN_UNITS` coordinates.
    fn remote_edge_metrics(
        edge: ScreenEdge,
        rem_x: i32,
        rem_y: i32,
        next_rem_x: i32,
        next_rem_y: i32,
        dx: i32,
        dy: i32,
    ) -> (i32, bool, i32, i32) {
        match edge {
            ScreenEdge::Bottom => (
                dy,
                next_rem_y >= SCREEN_UNITS,
                SCREEN_UNITS - rem_y,
                SCREEN_UNITS - next_rem_y,
            ),
            ScreenEdge::Top => (-dy, next_rem_y <= 0, rem_y, next_rem_y),
            ScreenEdge::Right => (
                dx,
                next_rem_x >= SCREEN_UNITS,
                SCREEN_UNITS - rem_x,
                SCREEN_UNITS - next_rem_x,
            ),
            ScreenEdge::Left => (-dx, next_rem_x <= 0, rem_x, next_rem_x),
        }
    }

    fn push(&mut self, kind: InputKind) {
        if self.pending.len() >= INPUT_BATCH_MAX {
            self.pending.pop_front();
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.pending.push_back(InputEvent { seq, kind });
    }

    /// Speed-aware gate for Top/Bottom edge crossings (menu bar / task bar
    /// redundancy). Returns true when the crossing may proceed:
    ///
    /// - a fast push (this event's into-edge |delta| >= fast_push_delta_px)
    ///   crosses immediately;
    /// - a slow glide must be inside the redundancy band (`in_band`) and
    ///   have stayed quiet (no further into-edge motion) for
    ///   `slow_dwell_ms` before the seat may flip;
    /// - a slow glide outside the band never crosses (and drops any dwell).
    ///
    /// Always true when the band is disabled (`band_px == 0`).
    ///
    /// Mutates quiet-period bookkeeping, hence `&mut self`.
    fn tb_band_gate(&mut self, in_band: bool, into_delta: i32) -> bool {
        if self.tb_band_px == 0 {
            return true;
        }
        if into_delta.abs() >= self.tb_fast_push_delta_px as i32 {
            // Deliberate push: cross now and forget any dwell.
            self.tb_band_quiet_since = None;
            return true;
        }
        if !in_band {
            // Outside the redundancy band (and not fast): keep waiting.
            self.tb_band_quiet_since = None;
            return false;
        }
        let now = std::time::Instant::now();
        match self.tb_band_quiet_since {
            Some(started) => {
                now.duration_since(started).as_millis() as u32 >= self.tb_slow_dwell_ms
            }
            None => {
                self.tb_band_quiet_since = Some(now);
                false
            }
        }
    }

    fn enter_remote_on_edge(&mut self, edge: ScreenEdge, x: i32, y: i32) -> ScreenEdge {
        self.x = x;
        self.y = y;
        let (rem_x, rem_y) = match edge {
            ScreenEdge::Right => (0, self.norm_y()),
            ScreenEdge::Left => (SCREEN_UNITS, self.norm_y()),
            ScreenEdge::Top => (self.norm_x(), SCREEN_UNITS),
            ScreenEdge::Bottom => (self.norm_x(), 0),
        };
        self.rem_x = rem_x;
        self.rem_y = rem_y;
        self.seat = CursorSeat::Remote;
        self.buttons_down = 0;
        self.remote_entered_at = Some(std::time::Instant::now());
        self.remote_peak_depth = 0;
        self.reset_stint_balance();
        self.remote_interior = false;
        self.last_crossed_edge = edge;
        self.remote_entry_edge = edge.opposite();
        self.remote_return_edges = edge.opposite().bit();
        self.remote_hop_edges = 0;
        self.local_return_edge_for_remote = [None; 4];
        self.pending_remote_hop = None;
        self.far_push_edge = None;
        self.tb_band_quiet_since = None;
        // Root-fix E: drop any stale frame lingering in the pending queue
        // (e.g. a remote-branch Move that raced a teardown) — the crossing
        // batch must be [Enter, Move{rem}].
        self.pending.clear();
        self.push(InputKind::Enter);
        self.push(InputKind::Move {
            x: self.rem_x,
            y: self.rem_y,
        });
        edge
    }

    pub fn local_move_delta(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> Option<ScreenEdge> {
        let y_clamped = y.clamp(0, self.height.saturating_sub(1));
        let x_clamped = x.clamp(0, self.width.saturating_sub(1));
        if self.seat == CursorSeat::Remote {
            let entry_edge = self.remote_entry_edge;
            // Fractional-accumulator normalization: keep the exact
            // `delta * SCREEN_UNITS * speed% / (dimension * 100)` remainder
            // between events so the applied remote displacement depends on
            // the total physical motion, not on how it was chunked into
            // events. Applied units come from the accumulator; truncation
            // error is carried, never dropped and never invented (a zero
            // delta still applies zero).
            //
            // v0.2.32: the dimension is the PEER screen's when known (the
            // tunnel accept carries it), so 1 local px moves 1 remote px at
            // 100 %. Dividing by the local size (legacy) made a 1920x1080
            // controller move only 0.77 pt per px on a 1470x956 Mac and
            // made X and Y speeds differ.
            let (div_x, div_y) = self.remote_delta_divisors();
            let pct = self.remote_speed_percent as i64;
            let (delta_x, new_frac_x) = if dx != 0 {
                let scaled = dx as i64 * SCREEN_UNITS as i64 * pct + self.rem_frac_x;
                let d = (scaled / div_x) as i32;
                let frac = scaled % div_x;
                (d, frac)
            } else {
                (0, self.rem_frac_x)
            };
            let (delta_y, new_frac_y) = if dy != 0 {
                let scaled = dy as i64 * SCREEN_UNITS as i64 * pct + self.rem_frac_y;
                let d = (scaled / div_y) as i32;
                let frac = scaled % div_y;
                (d, frac)
            } else {
                (0, self.rem_frac_y)
            };
            self.rem_frac_x = new_frac_x;
            self.rem_frac_y = new_frac_y;

            let next_rem_x = (self.rem_x + delta_x).clamp(0, SCREEN_UNITS);
            let next_rem_y = (self.rem_y + delta_y).clamp(0, SCREEN_UNITS);

            const REMOTE_INTERIOR_HYSTERESIS: i32 = SCREEN_UNITS / 50;
            let is_interior = match entry_edge {
                ScreenEdge::Bottom => next_rem_y < SCREEN_UNITS - REMOTE_INTERIOR_HYSTERESIS,
                ScreenEdge::Top => next_rem_y > REMOTE_INTERIOR_HYSTERESIS,
                ScreenEdge::Right => next_rem_x < SCREEN_UNITS - REMOTE_INTERIOR_HYSTERESIS,
                ScreenEdge::Left => next_rem_x > REMOTE_INTERIOR_HYSTERESIS,
            };
            if is_interior {
                self.remote_interior = true;
            }

            // Track stint balance relative to the entry edge for ReturnDiag.
            let (entry_push, _, _, entry_depth_after) = Self::remote_edge_metrics(
                entry_edge, self.rem_x, self.rem_y, next_rem_x, next_rem_y, dx, dy,
            );
            self.remote_peak_depth = self.remote_peak_depth.max(entry_depth_after);
            self.stint_events = self.stint_events.saturating_add(1);
            if entry_push > 0 {
                self.stint_toward_px = self.stint_toward_px.saturating_add(entry_push);
                self.stint_max_toward = self.stint_max_toward.max(entry_push);
            } else {
                self.stint_away_px = self.stint_away_px.saturating_add(-entry_push);
            }

            // v0.2.89: a held button no longer blocks the return — the
            // cross-screen file drag carries the cursor back with LMB down
            // (the node hands the dragged files over at the crossing).
            //
            // Deskflow-style sustained-push exit: any configured return edge
            // or multi-hop edge on the remote screen that receives an
            // accumulated push of FAR_PUSH_RETURN_PX (or entry ramp on
            // `entry_edge`) exits that edge cleanly.
            if self.session_mode {
                self.rem_x = next_rem_x;
                self.rem_y = next_rem_y;
                self.push(InputKind::Move {
                    x: next_rem_x,
                    y: next_rem_y,
                });
                self.x = x_clamped;
                self.y = y_clamped;
                return None;
            }
            let active_mask = {
                let m = self.remote_return_edges | self.remote_hop_edges;
                if m == 0 {
                    entry_edge.bit()
                } else {
                    m
                }
            };
            let mut active_push: Option<(ScreenEdge, i32, i32)> = None;
            let mut held_prev_edge = false;
            for cand in ScreenEdge::ALL {
                if active_mask & cand.bit() == 0 {
                    continue;
                }
                let (push_toward, at_edge, depth_before, _) = Self::remote_edge_metrics(
                    cand, self.rem_x, self.rem_y, next_rem_x, next_rem_y, dx, dy,
                );
                if self.far_push_edge == Some(cand) && at_edge && push_toward == 0 {
                    held_prev_edge = true;
                }
                if at_edge && push_toward > 0 {
                    let div = match cand {
                        ScreenEdge::Top | ScreenEdge::Bottom => div_y,
                        ScreenEdge::Left | ScreenEdge::Right => div_x,
                    };
                    let px_to_edge = (depth_before.max(0) as i64 * div
                        / (SCREEN_UNITS as i64 * pct.max(1)))
                        as i32;
                    let beyond = (push_toward - px_to_edge).max(0);
                    let replace = match active_push {
                        None => true,
                        Some((best_e, _, best_beyond)) => {
                            (self.far_push_edge == Some(cand) && self.far_push_edge != Some(best_e))
                                || beyond > best_beyond
                        }
                    };
                    if replace {
                        active_push = Some((cand, push_toward, beyond));
                    }
                }
            }

            let now = std::time::Instant::now();
            let window_expired = self
                .far_push_last
                .map(|t| now.duration_since(t) > Self::FAR_PUSH_WINDOW)
                .unwrap_or(true);
            match active_push {
                Some((cand_edge, _push_toward, push_beyond_edge)) => {
                    if window_expired || self.far_push_edge != Some(cand_edge) {
                        self.far_push_accum = 0;
                    }
                    self.far_push_edge = Some(cand_edge);
                    if push_beyond_edge > 0 {
                        self.far_push_accum = self.far_push_accum.saturating_add(push_beyond_edge);
                        self.far_push_last = Some(now);
                    }
                    let is_entry = cand_edge == entry_edge;
                    let required_push = if is_entry {
                        self.current_return_push_px(now)
                    } else {
                        Self::FAR_PUSH_RETURN_PX
                    };
                    let triggered =
                        (!is_entry || self.remote_interior) && self.far_push_accum >= required_push;

                    if triggered {
                        let is_hop = (self.remote_hop_edges & cand_edge.bit() != 0)
                            && (self.remote_return_edges & cand_edge.bit() == 0);
                        if is_hop {
                            self.rem_x = next_rem_x;
                            self.rem_y = next_rem_y;
                            self.pending_remote_hop = Some((cand_edge, next_rem_x, next_rem_y));
                            self.far_push_accum = 0;
                            self.far_push_last = None;
                            self.far_push_edge = None;
                            self.pending.clear();
                            self.push(InputKind::Leave);
                            self.x = x_clamped;
                            self.y = y_clamped;
                            return Some(cand_edge);
                        }
                        let landing_local_edge = self.local_return_edge_for_remote
                            [cand_edge.index()]
                        .unwrap_or(self.last_crossed_edge);
                        self.last_crossed_edge = landing_local_edge;
                        self.rem_x = next_rem_x;
                        self.rem_y = next_rem_y;
                        self.last_return_diag = Some(ReturnDiag {
                            elapsed_ms: self
                                .remote_entered_at
                                .map(|t| now.duration_since(t).as_millis() as u64)
                                .unwrap_or(0),
                            peak_depth: self.remote_peak_depth,
                            push: self.far_push_accum,
                            required_push,
                            away_px: self.stint_away_px,
                            toward_px: self.stint_toward_px,
                            events: self.stint_events,
                            max_toward: self.stint_max_toward,
                        });
                        self.seat = CursorSeat::Local;
                        self.buttons_down = 0;
                        self.remote_interior = false;
                        self.far_push_accum = 0;
                        self.far_push_last = None;
                        self.far_push_edge = None;
                        self.remote_hop_edges = 0;
                        self.pending_remote_hop = None;
                        self.pending.clear();
                        self.push(InputKind::Leave);
                        match landing_local_edge {
                            ScreenEdge::Top => {
                                self.x = self.denorm_x(self.rem_x);
                                // v0.2.26: same band-safe dock as force_local — the
                                // old y=16 parked inside the redundancy band and
                                // re-crossed on the next stray dy<=0 event.
                                self.y = self.band_safe_dock_y();
                            }
                            ScreenEdge::Bottom => {
                                self.x = self.denorm_x(self.rem_x);
                                self.y = self
                                    .height
                                    .saturating_sub(1)
                                    .saturating_sub(self.band_safe_dock_y());
                            }
                            ScreenEdge::Left => {
                                self.x = 16.min(self.width.saturating_sub(1));
                                self.y = self.denorm_y(self.rem_y);
                            }
                            ScreenEdge::Right => {
                                self.x = self.width.saturating_sub(17).max(0);
                                self.y = self.denorm_y(self.rem_y);
                            }
                        }
                        return Some(landing_local_edge);
                    }
                }
                None => {
                    if window_expired || !held_prev_edge {
                        self.far_push_accum = 0;
                        self.far_push_edge = None;
                    }
                }
            }

            // Wire economy (v0.2.30): only a CHANGED normalized position is
            // information for the target — the previous Move already parked
            // its cursor there.
            let rem_changed = next_rem_x != self.rem_x || next_rem_y != self.rem_y;
            self.rem_x = next_rem_x;
            self.rem_y = next_rem_y;
            self.x = x_clamped;
            self.y = y_clamped;
            if rem_changed {
                self.push(InputKind::Move {
                    x: self.rem_x,
                    y: self.rem_y,
                });
            }
            return None;
        }

        match self.edge {
            ScreenEdge::Right => {
                if x >= self.width && dx >= 0 {
                    return Some(self.enter_remote_on_edge(
                        ScreenEdge::Right,
                        self.width.saturating_sub(1),
                        y_clamped,
                    ));
                }
                if x < 0 {
                    self.x = 0;
                    self.y = y_clamped;
                    return None;
                }
            }
            ScreenEdge::Left => {
                if (x <= 0 && dx <= 0) || (x <= 4 && dx < 0) {
                    return Some(self.enter_remote_on_edge(ScreenEdge::Left, 0, y_clamped));
                }
                if x >= self.width {
                    self.x = self.width.saturating_sub(1);
                    self.y = y_clamped;
                    return None;
                }
            }
            ScreenEdge::Top => {
                let into_edge = dy <= 0 && y <= 8;
                let may_cross = if into_edge {
                    self.tb_band_gate(y <= self.tb_band_px as i32, dy)
                } else {
                    self.tb_band_quiet_since = None;
                    false
                };
                if may_cross {
                    return Some(self.enter_remote_on_edge(ScreenEdge::Top, x_clamped, 0));
                }
                if y >= self.height {
                    self.x = x_clamped;
                    self.y = self.height.saturating_sub(1);
                    return None;
                }
            }
            ScreenEdge::Bottom => {
                let into_edge = dy >= 0 && y >= self.height.saturating_sub(8);
                let may_cross = if into_edge {
                    let depth = self.height.saturating_sub(y);
                    self.tb_band_gate(depth <= self.tb_band_px as i32, dy)
                } else {
                    self.tb_band_quiet_since = None;
                    false
                };
                if may_cross {
                    return Some(self.enter_remote_on_edge(
                        ScreenEdge::Bottom,
                        x_clamped,
                        self.height.saturating_sub(1),
                    ));
                }
                if y <= 0 {
                    self.x = x_clamped;
                    self.y = 0;
                    return None;
                }
            }
        }
        self.x = x_clamped;
        self.y = y_clamped;
        None
    }

    pub fn local_key(&mut self, code: u16, down: bool, mods: u8) {
        if self.seat == CursorSeat::Remote {
            self.push(InputKind::Key { code, down, mods });
        }
    }

    /// Remote reports the cursor left back through its entry edge.
    pub fn on_remote_leave(&mut self) {
        self.seat = CursorSeat::Local;
        self.remote_interior = false;
        self.buttons_down = 0;
        self.rem_frac_x = 0;
        self.rem_frac_y = 0;
        self.far_push_accum = 0;
        self.far_push_last = None;
        self.far_push_edge = None;
        self.remote_hop_edges = 0;
        self.pending_remote_hop = None;
        // §180: dock Top/Bottom outside the redundancy band, same as
        // `force_local` and the far-push return (v0.2.26 lesson). The old
        // y=1 / height-1 park sat inside the band AND inside the y<=8
        // into-edge zone, while the Leave handler only disarms the keyboard
        // — the mouse hook keeps feeding `drive_input_delta`, so a stray
        // dy<=0 event at the dock armed the band dwell and the next one
        // re-crossed (ghost-controller class). Left/Right keep parking ON
        // the edge: the horizontal edge has no band gate.
        match self.last_crossed_edge {
            ScreenEdge::Right => self.x = self.width.saturating_sub(1),
            ScreenEdge::Left => self.x = 1.min(self.width.saturating_sub(1)),
            ScreenEdge::Top => {
                self.y = self.band_safe_dock_y();
                self.x = self.denorm_x(self.rem_x);
            }
            ScreenEdge::Bottom => {
                self.y = self
                    .height
                    .saturating_sub(1)
                    .saturating_sub(self.band_safe_dock_y());
                self.x = self.denorm_x(self.rem_x);
            }
        }
    }

    /// Peer input session died: keyboard/mouse return here (M3.2).
    pub fn on_peer_gone(&mut self) {
        self.session_mode = false;
        self.pending.clear();
        self.seat = CursorSeat::Local;
        self.remote_interior = false;
        self.buttons_down = 0;
        self.rem_frac_x = 0;
        self.rem_frac_y = 0;
        self.far_push_accum = 0;
        self.far_push_last = None;
        self.far_push_edge = None;
        self.remote_hop_edges = 0;
        self.pending_remote_hop = None;
        self.x = self.width / 2;
        self.y = self.height / 2;
    }

    pub fn drain(&mut self) -> Vec<InputEvent> {
        self.pending.drain(..).collect()
    }

    fn norm_x(&self) -> i32 {
        if self.width <= 1 {
            return 0;
        }
        // Round, not truncate: the remote side's pixel mapping rounds too.
        // Truncation on both hops shears every round trip in one direction,
        // so repeated crossings visibly walk the cursor (production bug).
        ((self.x as i64 * SCREEN_UNITS as i64 + (self.width as i64 - 1) / 2)
            / (self.width as i64 - 1)) as i32
    }

    fn norm_y(&self) -> i32 {
        if self.height <= 1 {
            return 0;
        }
        ((self.y as i64 * SCREEN_UNITS as i64 + (self.height as i64 - 1) / 2)
            / (self.height as i64 - 1)) as i32
    }

    /// Inverse of `norm_x`: map a remote 0..=1000 position back onto this
    /// screen's pixel axis. Used for the local landing position when the
    /// cursor returns from the target screen.
    fn denorm_x(&self, v: i32) -> i32 {
        // Round to nearest; must mirror norm_x so round trips are stable.
        ((v.clamp(0, SCREEN_UNITS) as i64 * (self.width.max(1) as i64 - 1)
            + SCREEN_UNITS as i64 / 2)
            / SCREEN_UNITS as i64) as i32
    }

    /// Inverse of `norm_y`; see `denorm_x`.
    fn denorm_y(&self, v: i32) -> i32 {
        ((v.clamp(0, SCREEN_UNITS) as i64 * (self.height.max(1) as i64 - 1)
            + SCREEN_UNITS as i64 / 2)
            / SCREEN_UNITS as i64) as i32
    }
}

/// Client-side apply: decode, drop old seq, inject, leave when returning through entry edge.
pub struct InputClient<S: InputSink> {
    sink: S,
    last_seq: u64,
    focused: bool,
    autonomous_leave: bool,
    allow_keyboard: bool,
    allow_mouse: bool,
    entry_edge: Option<ScreenEdge>,
    /// True after a focused move into the screen interior.
    interior: bool,
    dropped: u64,
    applied: u64,
    keys_down: std::collections::HashSet<u16>,
    buttons_down: u8,
}

impl<S: InputSink> InputClient<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            last_seq: 0,
            focused: false,
            autonomous_leave: false,
            allow_keyboard: true,
            allow_mouse: true,
            entry_edge: None,
            interior: false,
            dropped: 0,
            applied: 0,
            keys_down: std::collections::HashSet::new(),
            buttons_down: 0,
        }
    }

    pub fn set_allow_keyboard(&mut self, allow: bool) {
        if self.allow_keyboard != allow {
            self.allow_keyboard = allow;
            if !allow && !self.keys_down.is_empty() {
                let held: Vec<u16> = self.keys_down.drain().collect();
                for code in held {
                    self.sink.key(code, false, 0);
                }
            }
        }
    }

    pub fn set_allow_mouse(&mut self, allow: bool) {
        if self.allow_mouse != allow {
            self.allow_mouse = allow;
            if !allow && self.buttons_down != 0 {
                for &mask in &[BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_X1, BTN_X2] {
                    if (self.buttons_down & mask) != 0 {
                        self.sink.button(mask, false);
                    }
                }
                self.buttons_down = 0;
            }
        }
    }

    /// Enable legacy autonomous boundary leave for standalone tests.
    /// In production (Deskflow topology), the controlling server is the single
    /// source of truth for screen layout and boundary returns, and the secondary
    /// node acts as a pure slave sink.
    pub fn with_autonomous_leave(mut self, enabled: bool) -> Self {
        self.autonomous_leave = enabled;
        self
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn applied(&self) -> u64 {
        self.applied
    }

    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// Mouse buttons currently held by the controller on this screen
    /// (`BTN_*` mask). A held LMB at Leave means a drag is crossing back.
    pub fn buttons_down(&self) -> u8 {
        self.buttons_down
    }

    /// Hand ownership of a held `BTN_LEFT` to an asynchronous drag probe on
    /// `Leave` without injecting `LEFTUP` during `apply(Leave)`, keeping the
    /// OS drag session alive while keys and other buttons still release.
    pub fn take_left_button_for_drag_probe(&mut self) -> bool {
        if self.buttons_down & BTN_LEFT != 0 {
            self.buttons_down &= !BTN_LEFT;
            true
        } else {
            false
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }

    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    /// Advance monotonic sequence tracking without applying the event to the sink
    /// or changing focus (used when ignoring background frames while another peer
    /// or local controller session holds the seat).
    pub fn advance_seq_only(&mut self, seq: u64) {
        if seq > self.last_seq
            && (self.last_seq == 0 || seq <= self.last_seq.saturating_add(INPUT_SEQ_WINDOW))
        {
            self.last_seq = seq;
        }
    }

    /// Release all currently held mouse buttons and keys.
    /// This prevents stuck keys and stuck mouse buttons on seat transitions,
    /// boundary crossings, and unexpected disconnections.
    pub fn release_all_inputs(&mut self) {
        if self.buttons_down != 0 {
            let btns = [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_X1, BTN_X2];
            for &mask in &btns {
                if (self.buttons_down & mask) != 0 {
                    self.sink.button(mask, false);
                }
            }
            self.buttons_down = 0;
        }
        if !self.keys_down.is_empty() {
            let held: Vec<u16> = self.keys_down.drain().collect();
            for code in held {
                self.sink.key(code, false, 0);
            }
        }
    }

    /// Apply one event. Returns `Some(Leave)` when we must send leave back.
    pub fn apply(&mut self, ev: InputEvent) -> Result<Option<InputEvent>, CoreError> {
        if ev.seq <= self.last_seq {
            self.dropped = self.dropped.saturating_add(1);
            return Ok(None);
        }
        if self.last_seq != 0 && ev.seq > self.last_seq.saturating_add(INPUT_SEQ_WINDOW) {
            return Err(CoreError::InputSeqJump);
        }
        self.last_seq = ev.seq;
        match ev.kind {
            InputKind::Enter => {
                self.release_all_inputs();
                self.focused = true;
                self.entry_edge = None;
                self.interior = false;
                self.applied = self.applied.saturating_add(1);
                Ok(None)
            }
            InputKind::Leave => {
                self.release_all_inputs();
                self.focused = false;
                self.entry_edge = None;
                self.interior = false;
                self.applied = self.applied.saturating_add(1);
                Ok(None)
            }
            InputKind::Move { x, y } => {
                if !self.allow_mouse {
                    self.dropped = self.dropped.saturating_add(1);
                    return Ok(None);
                }
                if !self.focused {
                    // Resilient auto-focus on reconnect: if a remote controller reconnected
                    // and immediately transmits Move coordinates, accept focus instead of dropping.
                    self.focused = true;
                    self.entry_edge = None;
                    self.interior = false;
                }
                let leaving = if self.autonomous_leave {
                    let edge = *self.entry_edge.get_or_insert({
                        if x <= 0 {
                            ScreenEdge::Left
                        } else if x >= SCREEN_UNITS {
                            ScreenEdge::Right
                        } else if y <= 0 {
                            ScreenEdge::Top
                        } else if y >= SCREEN_UNITS {
                            ScreenEdge::Bottom
                        } else {
                            ScreenEdge::Left
                        }
                    });
                    const INTERIOR_HYSTERESIS: i32 = SCREEN_UNITS / 50;
                    let (is_interior, leaving) = match edge {
                        ScreenEdge::Left => (x > INTERIOR_HYSTERESIS, x <= 0 && self.interior),
                        ScreenEdge::Right => (
                            x < SCREEN_UNITS - INTERIOR_HYSTERESIS,
                            x >= SCREEN_UNITS && self.interior,
                        ),
                        ScreenEdge::Top => (y > INTERIOR_HYSTERESIS, y <= 0 && self.interior),
                        ScreenEdge::Bottom => (
                            y < SCREEN_UNITS - INTERIOR_HYSTERESIS,
                            y >= SCREEN_UNITS && self.interior,
                        ),
                    };
                    if is_interior {
                        self.interior = true;
                    }
                    leaving
                } else {
                    false
                };

                self.sink.move_abs(x, y);
                self.applied = self.applied.saturating_add(1);
                if leaving {
                    self.release_all_inputs();
                    self.focused = false;
                    self.entry_edge = None;
                    self.interior = false;
                    return Ok(Some(InputEvent::leave(ev.seq.saturating_add(1))));
                }
                Ok(None)
            }
            InputKind::Button { mask, down } => {
                if self.focused && self.allow_mouse {
                    if down {
                        self.buttons_down |= mask;
                    } else {
                        self.buttons_down &= !mask;
                    }
                    self.sink.button(mask, down);
                    self.applied = self.applied.saturating_add(1);
                } else {
                    self.dropped = self.dropped.saturating_add(1);
                }
                Ok(None)
            }
            InputKind::Wheel { dx, dy } => {
                if self.focused && self.allow_mouse {
                    self.sink.wheel(dx, dy);
                    self.applied = self.applied.saturating_add(1);
                } else {
                    self.dropped = self.dropped.saturating_add(1);
                }
                Ok(None)
            }
            InputKind::Key { code, down, mods } => {
                if self.focused && self.allow_keyboard {
                    if down {
                        self.keys_down.insert(code);
                    } else {
                        self.keys_down.remove(&code);
                    }
                    self.sink.key(code, down, mods);
                    self.applied = self.applied.saturating_add(1);
                } else {
                    self.dropped = self.dropped.saturating_add(1);
                }
                Ok(None)
            }
            InputKind::ClipHint => {
                self.applied = self.applied.saturating_add(1);
                Ok(None)
            }
            InputKind::Unicode { codepoint } => {
                if self.focused && self.allow_keyboard {
                    self.sink.unicode(codepoint);
                    self.applied = self.applied.saturating_add(1);
                } else {
                    self.dropped = self.dropped.saturating_add(1);
                }
                Ok(None)
            }
            InputKind::Touch {
                pointer_id,
                action,
                x,
                y,
                pressure,
            } => {
                if self.focused && self.allow_mouse {
                    self.sink.touch(pointer_id, action, x, y, pressure);
                    self.applied = self.applied.saturating_add(1);
                } else {
                    self.dropped = self.dropped.saturating_add(1);
                }
                Ok(None)
            }
            InputKind::DeviceAction { action } => {
                if self.focused && (self.allow_keyboard || self.allow_mouse) {
                    self.sink.device_action(action);
                    self.applied = self.applied.saturating_add(1);
                } else {
                    self.dropped = self.dropped.saturating_add(1);
                }
                Ok(None)
            }
        }
    }

    pub fn on_peer_gone(&mut self) {
        self.release_all_inputs();
        self.focused = false;
        self.interior = false;
    }
}

impl<S: InputSink> Drop for InputClient<S> {
    fn drop(&mut self) {
        self.release_all_inputs();
        self.sink.set_target_monitor_rect(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_roundtrip_not_json() {
        let ev = InputEvent::move_to(7, 12, 34);
        let frame = ev.to_frame().unwrap();
        assert!(is_input_type(frame.ty));
        assert_eq!(frame.flags & FLAG_MUST_UNDERSTAND, FLAG_MUST_UNDERSTAND);
        assert!(!frame.payload.starts_with(b"{"));
        assert_eq!(InputEvent::from_frame(&frame).unwrap(), ev);
        let key = InputEvent::key(8, 0x1E, true, 0);
        assert_eq!(
            InputEvent::from_frame(&key.to_frame().unwrap()).unwrap(),
            key
        );
    }

    #[test]
    fn reject_json_shaped_payload() {
        let frame = InnerFrame {
            ty: TYPE_INPUT_MOVE,
            flags: FLAG_MUST_UNDERSTAND,
            msg_id: 1,
            payload: br#"{"x":1,"y":2}"#.to_vec(),
        };
        assert_eq!(InputEvent::from_frame(&frame), Err(CoreError::InputFrame));
    }

    #[test]
    fn edge_enter_and_keyboard_follow() {
        let mut srv = InputServer::new(100, 50);
        assert_eq!(srv.local_move_delta(99, 10, 0, 0), None);
        assert_eq!(srv.seat(), CursorSeat::Local);
        assert_eq!(srv.local_move_delta(100, 10, 0, 0), Some(ScreenEdge::Right));
        assert_eq!(srv.seat(), CursorSeat::Remote);
        srv.local_key(0x1E, true, 0);
        srv.local_key(0x1E, false, 0);
        let out = srv.drain();
        assert_eq!(out[0].kind, InputKind::Enter);
        assert!(matches!(out[1].kind, InputKind::Move { x: 0, .. }));
        assert!(matches!(
            out[2].kind,
            InputKind::Key {
                code: 0x1E,
                down: true,
                ..
            }
        ));
        assert!(matches!(
            out[3].kind,
            InputKind::Key {
                code: 0x1E,
                down: false,
                ..
            }
        ));
    }

    #[test]
    fn one_hundred_round_trips_zero_loss() {
        let mut srv = InputServer::new(200, 100);
        let mut cli = InputClient::new(MemorySink::default()).with_autonomous_leave(true);
        let mut lost = 0u32;
        for _ in 0..100 {
            assert_eq!(srv.local_move_delta(200, 40, 0, 0), Some(ScreenEdge::Right));
            let batch = srv.drain();
            let mut seq = batch.last().map(|e| e.seq).unwrap_or(0);
            for ev in batch {
                if let Some(leave) = cli.apply(ev).unwrap() {
                    srv.note_seq(leave.seq);
                    srv.on_remote_leave();
                    let _ = cli.apply(leave).unwrap();
                }
            }
            if cli.focused() {
                seq = seq.saturating_add(1);
                let _ = cli
                    .apply(InputEvent::move_to(
                        seq,
                        SCREEN_UNITS / 25,
                        SCREEN_UNITS * 2 / 5,
                    ))
                    .unwrap();
                srv.note_seq(seq);
                seq = seq.saturating_add(1);
                if let Some(leave) = cli
                    .apply(InputEvent::move_to(seq, 0, SCREEN_UNITS * 2 / 5))
                    .unwrap()
                {
                    srv.note_seq(leave.seq);
                    srv.on_remote_leave();
                    let _ = cli.apply(leave).unwrap();
                }
            }
            if srv.seat() != CursorSeat::Local {
                lost += 1;
            }
            srv.local_move_delta(100, 40, 0, 0);
        }
        assert_eq!(lost, 0);
        assert_eq!(cli.dropped(), 0);
        assert_eq!(srv.seat(), CursorSeat::Local);
    }

    #[test]
    fn peer_gone_returns_cursor_home() {
        let mut srv = InputServer::new(80, 40);
        assert_eq!(srv.local_move_delta(80, 5, 0, 0), Some(ScreenEdge::Right));
        assert_eq!(srv.seat(), CursorSeat::Remote);
        srv.on_peer_gone();
        assert_eq!(srv.seat(), CursorSeat::Local);
        assert!(srv.drain().is_empty());
        let mut cli = InputClient::new(MemorySink::default());
        let _ = cli.apply(InputEvent::enter(1)).unwrap();
        assert!(cli.focused());
        cli.on_peer_gone();
        assert!(!cli.focused());
    }

    #[test]
    fn replayed_seq_is_dropped_not_applied() {
        let mut cli = InputClient::new(MemorySink::default());
        let _ = cli.apply(InputEvent::enter(1)).unwrap();
        let _ = cli.apply(InputEvent::move_to(2, 10, 10)).unwrap();
        let before = cli.applied();
        let _ = cli.apply(InputEvent::move_to(2, 99, 99)).unwrap();
        assert_eq!(cli.applied(), before);
        assert_eq!(cli.sink().cursor, (10, 10));
        assert!(cli.dropped() > 0);
    }

    #[test]
    fn advance_seq_only_tracks_seq_without_focus_or_sink_side_effects() {
        let mut cli = InputClient::new(MemorySink::default());
        cli.advance_seq_only(10);
        assert!(!cli.focused());
        assert_eq!(cli.applied(), 0);
        assert_eq!(cli.sink().cursor, (0, 0));

        // Subsequent Enter at seq 11 is accepted cleanly, while seq 10 is stale.
        let _ = cli.apply(InputEvent::move_to(10, 500, 500)).unwrap();
        assert!(!cli.focused());
        assert_eq!(cli.dropped(), 1);
        let _ = cli.apply(InputEvent::enter(11)).unwrap();
        assert!(cli.focused());
        assert_eq!(cli.applied(), 1);
    }

    #[test]
    fn remote_motion_is_forwarded_after_edge() {
        let mut srv = InputServer::new(100, 50);
        assert_eq!(srv.local_move_delta(100, 25, 0, 0), Some(ScreenEdge::Right));
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let cross = srv.drain();
        assert!(matches!(cross[0].kind, InputKind::Enter));

        // Delta-driven motion is the ONLY remote-seat input path in
        // production (hooks report deltas): the deleted absolute-coordinate
        // wrapper used to overwrite rem here, a semantic that never existed
        // on the wire path.
        srv.local_move_delta(80, 25, 5, 0);
        let out = srv.drain();
        assert_eq!(out.len(), 1, "remote motion must be forwarded");
        match out[0].kind {
            InputKind::Move { x, y } => {
                assert!(x > 0 && x <= SCREEN_UNITS);
                assert!(y > 0 && y <= SCREEN_UNITS);
            }
            other => panic!("expected Move, got {other:?}"),
        }
    }

    #[test]
    fn sink_trace_is_bounded() {
        let mut sink = MemorySink::default();
        for i in 0..(INPUT_SINK_TRACE_MAX as i32 + 50) {
            sink.move_abs(i, 0);
        }
        assert_eq!(sink.applied.len(), INPUT_SINK_TRACE_MAX);
        assert_eq!(sink.cursor, (INPUT_SINK_TRACE_MAX as i32 + 49, 0));
    }

    /// Same total physical displacement, different event chunking, must land
    /// the remote cursor at (approximately) the same place when no boundary
    /// is involved. Per-event integer normalization with no fractional
    /// accumulator violates this: small per-event deltas are promoted to a
    /// forced ±1, so many tiny events outrun one coalesced event carrying
    /// the same total displacement (production: Windows→Mac roaming speed
    /// depends on the mouse report rate and queue coalescing).
    #[test]
    fn remote_displacement_is_chunking_invariant_interior() {
        // width 1920: dx=1 normalizes to 1000/1920 = 0 -> forced signum(+1).
        let mut tiny = InputServer::new(1920, 1080);
        assert_eq!(
            tiny.local_move_delta(1920, 540, 1, 0),
            Some(ScreenEdge::Right)
        );
        let _ = tiny.drain(); // [Enter, Move{entry}]
        for _ in 0..192 {
            tiny.local_move_delta(1919, 540, 1, 0);
            let _ = tiny.drain();
        }
        let (tx, _) = tiny.remote_pos();

        let mut one = InputServer::new(1920, 1080);
        assert_eq!(
            one.local_move_delta(1920, 540, 1, 0),
            Some(ScreenEdge::Right)
        );
        let _ = one.drain();
        one.local_move_delta(1919, 540, 192, 0);
        let _ = one.drain();
        let (ox, _) = one.remote_pos();

        assert!(
            (tx - ox).abs() <= 2,
            "same total displacement must land equally: 192×dx=1 -> rem_x={tx}, 1×dx=192 -> rem_x={ox}"
        );
    }

    /// Windows twin: the hook derives deltas from consecutive cursor
    /// positions, and on entering Remote the cursor is parked AT the shared
    /// screen edge. If the OS clamps the cursor to the boundary while the
    /// user keeps pushing, every subsequent event reports dy=0 and the
    /// remote cursor freezes at the entry edge. The CORE contract pinned
    /// here: a zero-delta tail must never invent motion nor strand the
    /// seat, and once the hook recenter path supplies real inward deltas
    /// again, motion must resume from the held position.
    #[test]
    fn remote_seat_survives_zero_delta_tail_and_resumes_on_motion() {
        // 1920x1080, cross Bottom: remote entry (500, 0). band_px=0 keeps
        // the gate pass-through (set_tb_redundancy_band idempotent mirror);
        // into_edge still requires y within the last 8 rows, so drive the
        // cursor to the bottom edge with a fast dy first.
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_tb_redundancy_band(0, 120, 6);
        assert_eq!(
            srv.local_move_delta(960, 1072, 0, 40),
            Some(ScreenEdge::Bottom)
        );
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let _ = srv.drain();

        // OS-clamped tail: hook reports the same edge position, zero delta.
        for _ in 0..10 {
            srv.local_move_delta(960, 1079, 0, 0);
            let _ = srv.drain();
        }
        let (_, fy) = srv.remote_pos();
        assert_eq!(fy, 0, "zero-delta tail must not invent motion");
        assert_eq!(
            srv.seat(),
            CursorSeat::Remote,
            "tail must not strand the seat"
        );

        // Hook recentered the cursor to mid-screen; the first real event
        // after the settle reports zero delta (baseline forgotten), then
        // real inward motion resumes and MUST reach the interior.
        srv.local_move_delta(960, 540, 0, 0);
        let _ = srv.drain();
        for _ in 0..30 {
            srv.local_move_delta(960, 570, 0, 30);
            let _ = srv.drain();
        }
        let (_, ry) = srv.remote_pos();
        assert!(
            ry > 200,
            "real inward motion after the zero tail must advance the remote cursor, got rem_y={ry}"
        );
    }

    /// v0.2.30 wire economy: a Remote-seat event that leaves the normalized
    /// remote position unchanged carries no information for the target —
    /// the previous Move already placed the cursor there. Such events come
    /// from the OS-clamped zero-delta tail (Windows), the post-warp settle
    /// events whose deltas the macOS tap zeroes (4 per park warp), and
    /// sub-unit deltas whose fraction is still accumulating. They must
    /// still update the engine's bookkeeping (fraction carry, local x/y)
    /// but must NOT push a redundant Move frame; the first event that does
    /// change the remote position pushes exactly one.
    #[test]
    fn remote_seat_suppresses_move_frames_when_remote_position_unchanged() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_tb_redundancy_band(0, 120, 6);
        assert_eq!(
            srv.local_move_delta(960, 1072, 0, 40),
            Some(ScreenEdge::Bottom)
        );
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let entry = srv.drain();
        assert!(
            matches!(entry.as_slice(), [a, b]
                if matches!(a.kind, InputKind::Enter)
                    && matches!(b.kind, InputKind::Move { .. })),
            "entry must still push enter+move, got {entry:?}"
        );
        let before = srv.remote_pos();

        // Zero-delta tail / settle events: nothing changes, nothing pushed.
        for _ in 0..4 {
            assert_eq!(srv.local_move_delta(960, 540, 0, 0), None);
            let drained = srv.drain();
            assert!(
                drained.is_empty(),
                "zero-delta event must not push a redundant Move, got {drained:?}"
            );
        }
        assert_eq!(srv.remote_pos(), before);
        assert_eq!(srv.seat(), CursorSeat::Remote);

        // Sub-unit delta: on a (synthetic) 19 200 px wide peer, 1 px is 0.52
        // units — the first event carries the fraction without moving, the
        // second crosses the unit boundary and pushes exactly one Move.
        srv.set_remote_screen(Some((19_200, 1080)));
        assert_eq!(srv.local_move_delta(961, 540, 1, 0), None);
        assert!(
            srv.drain().is_empty(),
            "sub-unit delta with unchanged rem must not push a Move"
        );
        assert_eq!(srv.remote_pos(), before);
        assert_eq!(srv.local_move_delta(962, 540, 1, 0), None);
        let moved = srv.drain();
        assert_eq!(
            moved.len(),
            1,
            "unit-crossing delta pushes exactly one Move"
        );
        match moved[0].kind {
            InputKind::Move { x, y } => {
                assert_eq!((x, y), (before.0 + 1, before.1));
            }
            ref other => panic!("expected Move, got {other:?}"),
        }

        // A real inward delta still pushes one Move per event.
        assert_eq!(srv.local_move_delta(962, 570, 0, 30), None);
        let moved = srv.drain();
        assert_eq!(moved.len(), 1);
        let (_, ry) = srv.remote_pos();
        assert!(ry > before.1, "real inward motion must advance rem_y");
    }

    #[test]
    fn screen_edge_from_str_and_opposite() {
        assert_eq!(ScreenEdge::Left.opposite(), ScreenEdge::Right);
        assert_eq!(ScreenEdge::Right.opposite(), ScreenEdge::Left);
        assert_eq!(ScreenEdge::Top.opposite(), ScreenEdge::Bottom);
        assert_eq!(ScreenEdge::Bottom.opposite(), ScreenEdge::Top);

        assert_eq!("left".parse::<ScreenEdge>().unwrap(), ScreenEdge::Left);
        assert_eq!("right".parse::<ScreenEdge>().unwrap(), ScreenEdge::Right);
        assert_eq!("top".parse::<ScreenEdge>().unwrap(), ScreenEdge::Top);
        assert_eq!("up".parse::<ScreenEdge>().unwrap(), ScreenEdge::Top);
        assert_eq!("bottom".parse::<ScreenEdge>().unwrap(), ScreenEdge::Bottom);
        assert_eq!("down".parse::<ScreenEdge>().unwrap(), ScreenEdge::Bottom);
        assert!("invalid".parse::<ScreenEdge>().is_err());
    }

    #[test]
    fn four_directional_edge_crossing_and_round_trip() {
        const H: i32 = SCREEN_UNITS / 2;
        let edges = [
            (ScreenEdge::Right, (201, 50), (0, H), (H, H), (0, H)),
            (
                ScreenEdge::Left,
                (0, 50),
                (SCREEN_UNITS, H),
                (H, H),
                (SCREEN_UNITS, H),
            ),
            (
                ScreenEdge::Top,
                (100, 0),
                (H, SCREEN_UNITS),
                (H, H),
                (H, SCREEN_UNITS),
            ),
            (ScreenEdge::Bottom, (100, 101), (H, 0), (H, H), (H, 0)),
        ];

        for (edge, trigger_pos, expected_entry, interior_pos, leave_pos) in edges {
            let mut srv = InputServer::new(201, 101);
            srv.set_edge(edge);
            assert_eq!(srv.edge(), edge);

            // Cross into remote seat
            assert_eq!(
                srv.local_move_delta(trigger_pos.0, trigger_pos.1, 0, 0),
                Some(edge)
            );
            assert_eq!(srv.seat(), CursorSeat::Remote);
            let batch = srv.drain();
            assert_eq!(batch[0].kind, InputKind::Enter);
            match batch[1].kind {
                InputKind::Move { x, y } => {
                    assert_eq!(
                        (x, y),
                        expected_entry,
                        "edge {edge:?} expected entry {expected_entry:?}"
                    );
                }
                other => panic!("expected Move, got {other:?}"),
            }

            // Client applies Enter and initial Move
            let mut cli = InputClient::new(MemorySink::default()).with_autonomous_leave(true);
            for ev in batch {
                assert!(cli.apply(ev).unwrap().is_none());
            }
            assert!(cli.focused());

            // Move to interior
            let leave = cli
                .apply(InputEvent::move_to(10, interior_pos.0, interior_pos.1))
                .unwrap();
            assert!(leave.is_none());
            assert!(cli.focused());

            // Move back to entry edge -> triggers Leave!
            let leave = cli
                .apply(InputEvent::move_to(11, leave_pos.0, leave_pos.1))
                .unwrap();
            assert!(
                leave.is_some(),
                "edge {edge:?} should trigger Leave on return"
            );
            assert!(!cli.focused());

            // Remote reports leave -> Server returns to local seat
            srv.on_remote_leave();
            assert_eq!(srv.seat(), CursorSeat::Local);
        }
    }

    #[test]
    fn delta_bidirectional_return_and_force_local() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);

        // Move to top edge and enter Remote
        let edge = srv.local_move_delta(960, 0, 0, -10);
        assert_eq!(edge, Some(ScreenEdge::Top));
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let events = srv.drain();
        assert_eq!(events[0].kind, InputKind::Enter);
        assert_eq!(
            events[1].kind,
            InputKind::Move {
                x: 5003,
                y: SCREEN_UNITS
            }
        );

        // Roam upwards in remote
        let edge = srv.local_move_delta(960, 0, 0, -100);
        assert_eq!(edge, None);
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let events = srv.drain();
        match events[0].kind {
            InputKind::Move { x: _, y } => assert!(y < SCREEN_UNITS),
            _ => panic!("expected Move"),
        }

        // Pull back down towards local screen (dy > 0 and rem_y reaches bottom)
        let edge = srv.local_move_delta(960, 0, 0, 300);
        assert_eq!(edge, Some(ScreenEdge::Top));
        assert_eq!(srv.seat(), CursorSeat::Local);
        let events = srv.drain();
        assert_eq!(events[0].kind, InputKind::Leave);
        // v0.2.26: the return dock must sit OUTSIDE the redundancy band
        // (band_px=0 here -> band_safe_dock_y floors at 48); the old y=16
        // parked inside the band and re-crossed on the next stray dy<=0
        // event (production ghost-controller bounce loop).
        assert_eq!(
            srv.local_pos().1,
            48,
            "far-push return dock outside the band"
        );

        // Test force_local
        srv.local_move_delta(960, 0, 0, -10);
        assert_eq!(srv.seat(), CursorSeat::Remote);
        srv.force_local();
        assert_eq!(srv.seat(), CursorSeat::Local);
        let events = srv.drain();
        assert_eq!(events[events.len() - 1].kind, InputKind::Leave);
    }

    /// v0.2.32 ramp: a residual push inside the entry grace (below the
    /// raised threshold) must not return the seat; the same push after the
    /// grace clears the base threshold and returns normally.
    #[test]
    fn entry_return_grace_blocks_residual_return_then_allows_it() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);
        srv.set_entry_return_grace(std::time::Duration::from_millis(300));

        assert_eq!(srv.local_move_delta(960, 0, 0, -10), Some(ScreenEdge::Top));
        assert_eq!(srv.seat(), CursorSeat::Remote);
        srv.drain();
        // Interior move (973 units, past the 20-unit hysteresis), then a
        // 30 px push back onto the shared edge within the grace: the legacy
        // engine would return here (30 px >= 12), the ramp demands up to
        // 48 px this early.
        assert_eq!(srv.local_move_delta(960, 0, 0, -30), None);
        assert_eq!(srv.local_move_delta(960, 0, 0, 30), None);
        assert_eq!(
            srv.seat(),
            CursorSeat::Remote,
            "ramp must block the residual return"
        );

        std::thread::sleep(std::time::Duration::from_millis(320));
        assert_eq!(srv.local_move_delta(960, 0, 0, 30), Some(ScreenEdge::Top));
        assert_eq!(srv.seat(), CursorSeat::Local);
        let events = srv.drain();
        assert_eq!(events.last().unwrap().kind, InputKind::Leave);
    }

    /// The core default keeps the legacy instant return (every existing
    /// crossing test relies on it); only an explicit grace changes it.
    #[test]
    fn entry_return_grace_defaults_to_zero() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);
        assert_eq!(srv.local_move_delta(960, 0, 0, -10), Some(ScreenEdge::Top));
        srv.drain();
        assert_eq!(srv.local_move_delta(960, 0, 0, -100), None);
        assert_eq!(srv.local_move_delta(960, 0, 0, 300), Some(ScreenEdge::Top));
        assert_eq!(srv.seat(), CursorSeat::Local);
    }

    /// v0.2.32: the return push required at the shared edge decays linearly
    /// from 10x (v0.2.38; 4x in v0.2.32) the base threshold at the instant
    /// of entry down to the base
    /// threshold when the grace ends; with no grace (or after it) the base
    /// threshold applies.
    #[test]
    fn return_push_threshold_decays_linearly_over_the_entry_grace() {
        use std::time::Duration;
        let g = Duration::from_millis(3000);
        let base = InputServer::FAR_PUSH_RETURN_PX;
        assert_eq!(
            InputServer::required_return_push_px(Duration::ZERO, g),
            base * 10
        );
        assert_eq!(
            InputServer::required_return_push_px(Duration::from_millis(1500), g),
            base * 10 - (base * 9) / 2
        );
        assert_eq!(InputServer::required_return_push_px(g, g), base);
        assert_eq!(InputServer::required_return_push_px(g * 2, g), base);
        assert_eq!(
            InputServer::required_return_push_px(Duration::ZERO, Duration::ZERO),
            base
        );
    }

    /// v0.2.32: inside the grace a RESIDUAL push (above the legacy 12 px but
    /// below the ramped threshold) must not return, while a DELIBERATE flick
    /// returns immediately — the v0.2.31 hard cut blocked both and then let
    /// the residual momentum bounce the seat the instant the grace expired
    /// (production 2026-11-13: five bounces each ~1.0 s after entry).
    #[test]
    fn entry_return_ramp_ignores_residual_push_but_honors_deliberate_flick() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);
        srv.set_entry_return_grace(std::time::Duration::from_millis(3000));

        assert_eq!(srv.local_move_delta(960, 0, 0, -10), Some(ScreenEdge::Top));
        srv.drain();
        // Shallow interior (rem_y 1000 -> 972, past the 20-unit hysteresis).
        assert_eq!(srv.local_move_delta(960, 0, 0, -30), None);
        // Residual drift back onto the shared edge: 20 px (not at edge yet)
        // then 15 px (saturated at the edge, counted). Legacy threshold 12
        // would return on the second event.
        assert_eq!(srv.local_move_delta(960, 0, 0, 20), None);
        assert_eq!(srv.local_move_delta(960, 0, 0, 15), None);
        assert_eq!(
            srv.seat(),
            CursorSeat::Remote,
            "residual 15 px push inside the grace must not return"
        );
        // A deliberate flick clears even the entry-time threshold.
        assert_eq!(srv.local_move_delta(960, 0, 0, 300), Some(ScreenEdge::Top));
        assert_eq!(srv.seat(), CursorSeat::Local);
        let events = srv.drain();
        assert_eq!(events.last().unwrap().kind, InputKind::Leave);
    }

    /// v0.2.38 (production 2026-11-13 19:27, five Windows→Mac bounces each
    /// 0.34–0.63 s after entry): the user strokes down, the cursor crosses
    /// late in the stroke and only travels a shallow distance into the
    /// peer, then the hand's lift-and-reset stroke drags it back up. Only
    /// the motion that goes PAST the shared edge is a push against it; the
    /// travel back to the edge is not. Counting the whole event delta made
    /// a ~50 px reset stroke clear the entry-time threshold.
    #[test]
    fn shallow_entry_reset_stroke_does_not_bounce_the_seat_back() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_remote_screen(Some((1920, 1080)));
        srv.set_entry_return_grace(std::time::Duration::from_millis(3000));

        assert_eq!(
            srv.local_move_delta(729, 1079, 0, 4),
            Some(ScreenEdge::Bottom)
        );
        srv.drain();
        // Residual stroke momentum: 40 px into the peer (past hysteresis).
        assert_eq!(srv.local_move_delta(960, 540, 0, 40), None);
        // Lift-and-reset stroke: 10 x 9 px upward (90 px, ~50 px of it
        // beyond the shared edge).
        for _ in 0..10 {
            assert_eq!(srv.local_move_delta(960, 531, 0, -9), None);
        }
        assert_eq!(
            srv.seat(),
            CursorSeat::Remote,
            "a reset stroke right after a shallow entry must not return"
        );
    }

    /// The deliberate return right after an accidental crossing still works
    /// inside the entry grace: a real flick back pushes far past the edge.
    #[test]
    fn deliberate_flick_back_right_after_entry_still_returns() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_remote_screen(Some((1920, 1080)));
        srv.set_entry_return_grace(std::time::Duration::from_millis(3000));

        assert_eq!(
            srv.local_move_delta(729, 1079, 0, 4),
            Some(ScreenEdge::Bottom)
        );
        srv.drain();
        assert_eq!(srv.local_move_delta(960, 540, 0, 40), None);
        assert_eq!(
            srv.local_move_delta(960, 340, 0, -200),
            Some(ScreenEdge::Bottom)
        );
        assert_eq!(srv.seat(), CursorSeat::Local);
    }

    /// The return reports its own evidence (time since entry, deepest
    /// interior travel, the push that cleared the threshold) so a
    /// production bounce can be attributed from the log alone.
    #[test]
    fn return_records_entry_elapsed_peak_depth_and_push() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_remote_screen(Some((1920, 1080)));

        assert!(srv.last_return_diag().is_none());
        assert_eq!(
            srv.local_move_delta(729, 1079, 0, 4),
            Some(ScreenEdge::Bottom)
        );
        assert_eq!(srv.local_move_delta(960, 540, 0, 108), None);
        assert_eq!(srv.local_move_delta(960, 540, 0, -54), None);
        assert_eq!(
            srv.local_move_delta(960, 540, 0, -108),
            Some(ScreenEdge::Bottom)
        );
        let diag = srv.last_return_diag().expect("return diag");
        assert_eq!(diag.peak_depth, SCREEN_UNITS / 10);
        assert_eq!(diag.required_push, InputServer::FAR_PUSH_RETURN_PX);
        assert!(diag.push >= 50 && diag.push <= 60, "push={}", diag.push);
        assert!(diag.elapsed_ms < 1000);
    }

    /// v0.2.39: the return also reports the raw stroke balance of the
    /// stint (local px moved away from vs toward the shared edge, event
    /// count, largest single toward-edge event) so a production bounce
    /// separates a hand scrubbing back and forth (large away AND toward)
    /// from a biased delta stream (small away, steady toward).
    #[test]
    fn return_records_stint_stroke_balance() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_remote_screen(Some((1920, 1080)));

        assert_eq!(
            srv.local_move_delta(729, 1079, 0, 4),
            Some(ScreenEdge::Bottom)
        );
        assert_eq!(srv.local_move_delta(960, 540, 3, 108), None);
        assert_eq!(srv.local_move_delta(960, 540, 0, 20), None);
        assert_eq!(srv.local_move_delta(960, 540, 0, -54), None);
        assert_eq!(
            srv.local_move_delta(960, 540, 0, -108),
            Some(ScreenEdge::Bottom)
        );
        let diag = srv.last_return_diag().expect("return diag");
        assert_eq!(diag.away_px, 128);
        assert_eq!(diag.toward_px, 162);
        assert_eq!(diag.events, 4);
        assert_eq!(diag.max_toward, 108);

        // The next stint starts from a clean balance.
        assert_eq!(
            srv.local_move_delta(729, 1079, 0, 4),
            Some(ScreenEdge::Bottom)
        );
        assert_eq!(srv.local_move_delta(960, 540, 0, 108), None);
        assert_eq!(
            srv.local_move_delta(960, 540, 0, -400),
            Some(ScreenEdge::Bottom)
        );
        let diag = srv.last_return_diag().expect("second return diag");
        assert_eq!(diag.away_px, 108);
        assert_eq!(diag.toward_px, 400);
        assert_eq!(diag.events, 2);
        assert_eq!(diag.max_toward, 400);
    }

    /// v0.2.32: with the peer's screen known, remote-seat deltas normalize
    /// by the REMOTE dimension so one local px moves one remote px/pt on
    /// both axes. Normalizing by the local 1920x1080 against a 1470x956
    /// peer gave 0.77 / 0.89 pt per px (slow and anisotropic).
    #[test]
    fn remote_screen_normalizes_deltas_by_peer_dimensions() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_remote_screen(Some((1470, 956)));
        assert_eq!(
            srv.local_move_delta(960, 1080, 0, 10),
            Some(ScreenEdge::Bottom)
        );
        srv.drain();
        let (rx0, ry0) = srv.remote_pos();
        // 147 px = 10% of the remote width = SCREEN_UNITS / 10.
        assert_eq!(srv.local_move_delta(960, 540, 147, 0), None);
        // 478 px = 50% of the remote height = SCREEN_UNITS / 2.
        assert_eq!(srv.local_move_delta(960, 540, 0, 478), None);
        let (rx1, ry1) = srv.remote_pos();
        assert_eq!(
            (rx1 - rx0, ry1 - ry0),
            (SCREEN_UNITS / 10, SCREEN_UNITS / 2)
        );

        // Clearing the peer screen falls back to the local normalization
        // (192 px = 10% of the local width).
        srv.set_remote_screen(None);
        assert_eq!(srv.local_move_delta(960, 540, 192, 0), None);
        let (rx2, _) = srv.remote_pos();
        assert_eq!(rx2 - rx1, SCREEN_UNITS / 10);
    }

    /// v0.2.32: `remote_speed_percent` scales the normalized remote delta
    /// (100 = 1:1 against the peer screen; 150 = 1.5x).
    #[test]
    fn remote_speed_percent_scales_remote_deltas() {
        let mut srv = InputServer::new(1000, 1000);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_remote_screen(Some((1000, 1000)));
        srv.set_remote_speed_percent(150);
        assert_eq!(
            srv.local_move_delta(500, 1000, 0, 10),
            Some(ScreenEdge::Bottom)
        );
        srv.drain();
        let (rx0, _) = srv.remote_pos();
        assert_eq!(srv.local_move_delta(500, 500, 100, 0), None);
        let (rx1, _) = srv.remote_pos();
        assert_eq!(rx1 - rx0, SCREEN_UNITS * 15 / 100);
        // 0 is not a valid speed: it clamps to the minimum, never freezes.
        srv.set_remote_speed_percent(0);
        assert_eq!(srv.local_move_delta(500, 500, 100, 0), None);
        let (rx2, _) = srv.remote_pos();
        assert!(rx2 > rx1, "a zero speed must not freeze the remote cursor");
    }

    #[test]
    fn cross_screen_position_mapping_is_proportional_both_directions() {
        let mut srv = InputServer::new(1000, 500);
        srv.set_edge(ScreenEdge::Top);

        // 1. Cross at local x=250 (25% of the local width): the entry Move
        // on the target must carry the proportionally mapped x, not a stale
        // remembered position.
        assert_eq!(srv.local_move_delta(250, 0, 0, -10), Some(ScreenEdge::Top));
        let events = srv.drain();
        assert_eq!(events[0].kind, InputKind::Enter);
        match events[1].kind {
            InputKind::Move { x, y } => assert_eq!((x, y), (2503, SCREEN_UNITS)),
            other => panic!("expected Move, got {other:?}"),
        }

        // 2. Roam into the target interior (small steps; large dy would hit
        // the return guard because the entry parks at the shared edge).
        assert_eq!(srv.local_move_delta(250, 0, 0, -40), None);
        let _ = srv.drain();
        assert_eq!(srv.seat(), CursorSeat::Remote);

        // 3. Return home: the local landing x must be the inverse mapping of
        // the last remote x (Deskflow OSXScreen semantics), parked just
        // outside the redundancy band — NOT the raw hook position (which
        // sits wherever the parked local cursor was left). 60 px: 40 back
        // to the shared edge plus a 20 px push past it (v0.2.38 counts only
        // the overshoot).
        assert_eq!(srv.local_move_delta(250, 0, 0, 60), Some(ScreenEdge::Top));
        let _ = srv.drain();
        assert_eq!(srv.seat(), CursorSeat::Local);
        let (lx, ly) = srv.local_pos();
        assert_eq!(ly, 48, "band-safe dock (band_px=0 -> floor 48)");
        // denorm(2503) = 250 with round-to-nearest; the old truncating map
        // gave 249 and sheared every round trip.
        assert_eq!(lx, 250, "return x = denorm(rem_x)");

        // 4. Cross again at a different position: the entry must use the
        // FRESH exit position, never the previous session's remote pos.
        assert_eq!(srv.local_move_delta(750, 0, 0, -10), Some(ScreenEdge::Top));
        let events = srv.drain();
        match events[1].kind {
            // norm(750) = 7508 with round-to-nearest (750*10000/999 =
            // 7507.5); denorm maps it back to exactly 750.
            InputKind::Move { x, y } => assert_eq!((x, y), (7508, SCREEN_UNITS)),
            other => panic!("expected Move, got {other:?}"),
        }

        // 5. Emergency force_local maps the landing position the same way.
        assert_eq!(srv.local_move_delta(750, 0, 0, -40), None);
        srv.force_local();
        assert_eq!(srv.seat(), CursorSeat::Local);
        let (lx, ly) = srv.local_pos();
        assert_eq!(ly, 48, "force_local dock outside the band");
        // norm(750) = 7508 (rounded), denorm(7508) = 750 (rounded): the round
        // trip returns exactly to the origin — the truncating chain
        // (750 -> 749) walked a pixel per emergency return.
        assert_eq!(lx, 750, "force_local x = denorm(rem_x)");
    }

    #[test]
    fn tb_band_dock_never_recrosses_from_a_stray_quiet_event() {
        // v0.2.26 ghost-controller bounce loop regression: the rescue /
        // far-push return used to dock at y=16, INSIDE the 24px redundancy
        // band. There the band gate's slow-dwell path (quiet >= 120ms —
        // trivially true when nobody touches the mouse) turned any stray
        // dy<=0 event (a warp echo that missed the echo gate) into an
        // instant re-crossing: the node became a ghost controller, the
        // target's physical mouse was swallowed, and the watcher
        // rescue->pre-arm->crossing loop ran every ~13s.
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);
        srv.set_tb_redundancy_band(24, 120, 6);

        // Enter remote, then emergency-rescue back to local.
        assert_eq!(srv.local_move_delta(960, 4, 0, -10), Some(ScreenEdge::Top));
        let _ = srv.drain();
        srv.force_local();
        let _ = srv.drain();
        let (lx, ly) = srv.local_pos();
        assert_eq!(lx, 960);
        assert!(ly > 24, "dock y={ly} must sit outside the 24px band");

        // The exact production ghost event: a single stray dy<=0 event at
        // the dock, after a long quiet period (no arm, no dwell history).
        // From OUTSIDE the band it must NOT cross — even as a "fast push" —
        // because the position is not at the edge (y > 8).
        assert_eq!(
            srv.local_move_delta(lx, ly, 0, -2),
            None,
            "stray quiet event at the band-safe dock must not re-cross"
        );
        assert_eq!(srv.seat(), CursorSeat::Local);
        let _ = srv.drain();

        // And a real user approach still crosses: glide into the band, then
        // hold quiet past the 120ms dwell. (The -6 in-band arrival itself is
        // a fast push and crosses immediately — assert that path too.)
        assert_eq!(
            srv.local_move_delta(960, 40, 0, -10),
            None,
            "glide outside the band stays local"
        );
        assert_eq!(
            srv.local_move_delta(960, 6, 0, -6),
            Some(ScreenEdge::Top),
            "fast in-band push crosses immediately"
        );
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let _ = srv.drain();
        srv.force_local();
        let _ = srv.drain();
        // Slow-dwell path: land in the band gently (dy < fast push), then
        // hold quiet past the 120ms dwell.
        assert_eq!(srv.local_move_delta(960, 40, 0, -4), None);
        assert_eq!(
            srv.local_move_delta(960, 6, 0, -4),
            None,
            "slow in-band arrival waits"
        );
        std::thread::sleep(std::time::Duration::from_millis(140));
        assert_eq!(
            srv.local_move_delta(960, 6, 0, 0),
            Some(ScreenEdge::Top),
            "real sustained edge push still crosses after the dwell"
        );
        assert_eq!(srv.seat(), CursorSeat::Remote);
    }

    #[test]
    fn on_remote_leave_dock_never_recrosses_from_a_stray_quiet_event() {
        // §180 twin of the v0.2.26 regression above, for the OTHER return
        // path: when the target reports the cursor left through its entry
        // edge, `on_remote_leave` parks the controller-side engine on the
        // crossed edge. The old park put Top at y=1 / Bottom at height-1 —
        // INSIDE the redundancy band AND inside the y<=8 into-edge zone —
        // while the Leave handler only disarms the keyboard (the mouse hook
        // keeps feeding drive_input_delta). Any stray dy<=0 event at that
        // dock (warp echo missing the echo gate, window-server stray) armed
        // the band dwell, and the next stray event 120ms later re-crossed —
        // the same ghost-controller bounce the force_local / far-push
        // returns already dock outside the band for.
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);
        srv.set_tb_redundancy_band(24, 120, 6);

        // Enter remote at Top, then have the target report the leave.
        assert_eq!(srv.local_move_delta(960, 4, 0, -10), Some(ScreenEdge::Top));
        let _ = srv.drain();
        srv.on_remote_leave();
        assert_eq!(srv.seat(), CursorSeat::Local);
        let (lx, ly) = srv.local_pos();
        assert!(ly > 24, "leave dock y={ly} must sit outside the 24px band");

        // Stray quiet event at the leave dock must not re-cross.
        assert_eq!(
            srv.local_move_delta(lx, ly, 0, -2),
            None,
            "stray quiet event at the on_remote_leave dock must not re-cross"
        );
        assert_eq!(srv.seat(), CursorSeat::Local);
        let _ = srv.drain();

        // Bottom twin.
        let mut bot = InputServer::new(1920, 1080);
        bot.set_edge(ScreenEdge::Bottom);
        bot.set_tb_redundancy_band(24, 120, 6);
        assert_eq!(
            bot.local_move_delta(960, 1076, 0, 10),
            Some(ScreenEdge::Bottom)
        );
        let _ = bot.drain();
        bot.on_remote_leave();
        assert_eq!(bot.seat(), CursorSeat::Local);
        let (bx, by) = bot.local_pos();
        assert!(
            by < 1080 - 24,
            "leave dock y={by} must sit outside the bottom band"
        );
        assert_eq!(
            bot.local_move_delta(bx, by, 0, 2),
            None,
            "stray quiet event at the bottom leave dock must not re-cross"
        );
        assert_eq!(bot.seat(), CursorSeat::Local);
    }

    #[test]
    fn tb_redundancy_band_speed_semantics() {
        // Defaults in InputServer::new keep the legacy instant cross (band
        // disabled, band_px=0) — the pre-gate behavior all existing tests
        // assert.
        let mut disabled = InputServer::new(1920, 1080);
        disabled.set_edge(ScreenEdge::Top);
        assert_eq!(
            disabled.local_move_delta(960, 0, 0, 0),
            Some(ScreenEdge::Top)
        );
        assert_eq!(disabled.seat(), CursorSeat::Remote);

        // Enabled band: slow glide (|dy| < fast threshold) inside the band
        // must NOT cross on the first event; after the quiet dwell elapses
        // the next boundary event crosses. A fast push crosses immediately.
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);
        srv.set_tb_redundancy_band(24, 120, 6);

        // Slow glide toward the menu bar: no crossing while dwell arms.
        assert_eq!(
            srv.local_move_delta(960, 3, 0, -1),
            None,
            "slow glide into the band must not cross instantly"
        );
        assert_eq!(srv.seat(), CursorSeat::Local);
        assert_eq!(srv.local_move_delta(960, 1, 0, -1), None);
        assert_eq!(
            srv.local_move_delta(960, 0, 0, 0),
            None,
            "clamped tail with zero delta still waits out the dwell"
        );
        assert_eq!(srv.seat(), CursorSeat::Local);

        // Quiet dwell completed (test sleeps past slow_dwell_ms): the very
        // next boundary event honors the rest and crosses.
        std::thread::sleep(std::time::Duration::from_millis(140));
        assert_eq!(
            srv.local_move_delta(960, 0, 0, 0),
            Some(ScreenEdge::Top),
            "settled slow glide crosses after the quiet dwell"
        );
        assert_eq!(srv.seat(), CursorSeat::Remote);
        srv.on_remote_leave();
        assert_eq!(srv.seat(), CursorSeat::Local);

        // §171-B: outgoing motion voids an in-flight slow dwell. Arm the
        // dwell, pull away from the edge (dy > 0), come back after the dwell
        // budget — the stale quiet timer must NOT let the visit cross.
        let mut away = InputServer::new(1920, 1080);
        away.set_edge(ScreenEdge::Top);
        away.set_tb_redundancy_band(24, 120, 6);
        assert_eq!(away.local_move_delta(960, 3, 0, -1), None, "arm the dwell");
        assert_eq!(
            away.local_move_delta(960, 40, 0, 4),
            None,
            "outgoing glide must not cross"
        );
        std::thread::sleep(std::time::Duration::from_millis(140));
        assert_eq!(
            away.local_move_delta(960, 2, 0, -1),
            None,
            "stale dwell from the earlier visit must not survive the away trip"
        );

        // Fast push: crosses on the first event without any dwell.
        let mut fast = InputServer::new(1920, 1080);
        fast.set_edge(ScreenEdge::Top);
        fast.set_tb_redundancy_band(24, 120, 6);
        assert_eq!(
            fast.local_move_delta(960, 5, 0, -8),
            Some(ScreenEdge::Top),
            "fast push must cross immediately"
        );
        assert_eq!(fast.seat(), CursorSeat::Remote);

        // Outside the band a slow glide never crosses (and resets dwell):
        // y=30 is deeper than the 24px band.
        let mut outside = InputServer::new(1920, 1080);
        outside.set_edge(ScreenEdge::Top);
        outside.set_tb_redundancy_band(24, 120, 6);
        assert_eq!(
            outside.local_move_delta(960, 30, 0, -1),
            None,
            "slow glide outside the band must not arm"
        );
        std::thread::sleep(std::time::Duration::from_millis(140));
        assert_eq!(
            outside.local_move_delta(960, 30, 0, 0),
            None,
            "dwelling outside the band never crosses"
        );
        assert_eq!(outside.seat(), CursorSeat::Local);

        // Bottom mirror: slow glide toward the task bar waits; fast push
        // crosses instantly.
        let mut bottom = InputServer::new(1920, 1080);
        bottom.set_edge(ScreenEdge::Bottom);
        bottom.set_tb_redundancy_band(24, 120, 6);
        assert_eq!(
            bottom.local_move_delta(960, 1079, 0, 1),
            None,
            "slow glide into the bottom band must not cross instantly"
        );
        assert_eq!(bottom.seat(), CursorSeat::Local);
        std::thread::sleep(std::time::Duration::from_millis(140));
        assert_eq!(
            bottom.local_move_delta(960, 1079, 0, 0),
            Some(ScreenEdge::Bottom),
            "settled slow glide crosses after dwell"
        );

        let mut bottom_fast = InputServer::new(1920, 1080);
        bottom_fast.set_edge(ScreenEdge::Bottom);
        bottom_fast.set_tb_redundancy_band(24, 120, 6);
        assert_eq!(
            bottom_fast.local_move_delta(960, 1075, 0, 8),
            Some(ScreenEdge::Bottom),
            "fast push must cross immediately"
        );
    }

    #[test]
    fn tb_band_config_mirror_is_idempotent() {
        // The node mirrors persisted band config into the engine on every
        // mouse event (drive_input_delta). Re-asserting identical values must
        // NOT reset the quiet-dwell timestamp — otherwise the 120ms dwell
        // could never accumulate and a resting hand at the OS-clamped edge
        // (y=height-1, dy=0) could never cross. Regression for the Windows
        // bottom-edge dead band after v0.2.6.
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_tb_redundancy_band(24, 120, 6);

        // First in-band event arms the dwell...
        assert_eq!(srv.local_move_delta(960, 1079, 0, 1), None);
        // ...and repeated identical config mirrors (one per event) must leave
        // the armed dwell intact. Before the fix each mirror reset it.
        for _ in 0..50 {
            srv.set_tb_redundancy_band(24, 120, 6);
        }
        assert_eq!(srv.local_move_delta(960, 1079, 0, 0), None);
        srv.set_tb_redundancy_band(24, 120, 6);
        std::thread::sleep(std::time::Duration::from_millis(140));
        srv.set_tb_redundancy_band(24, 120, 6);
        assert_eq!(
            srv.local_move_delta(960, 1079, 0, 0),
            Some(ScreenEdge::Bottom),
            "identical config mirrors must not starve the slow dwell"
        );

        // A genuine config change must still reset the dwell.
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Bottom);
        srv.set_tb_redundancy_band(24, 120, 6);
        assert_eq!(srv.local_move_delta(960, 1079, 0, 1), None);
        srv.set_tb_redundancy_band(24, 120, 300);
        std::thread::sleep(std::time::Duration::from_millis(140));
        assert_eq!(
            srv.local_move_delta(960, 1079, 0, 0),
            None,
            "changed dwell config must re-arm the quiet timer"
        );
    }

    #[test]
    fn force_remote_center_mirrors_center_into_remote_coords() {
        // §171-D: the ADR-138 session promotion emits [Enter, Move{center}]
        // but must also mirror SCREEN_UNITS/2 into rem_x/rem_y — force_local
        // maps the park position back from denorm_y(rem_y), so a promotion
        // that leaves the pre-session rem in place docks the cursor at a
        // location the viewer never showed.
        let mut srv = InputServer::new(1920, 1080);
        srv.force_remote_center();
        assert_eq!(srv.remote_pos(), (SCREEN_UNITS / 2, SCREEN_UNITS / 2));
        let events = srv.drain();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0].kind, InputKind::Enter));
        match events[1].kind {
            InputKind::Move { x, y } => {
                assert_eq!((x, y), (SCREEN_UNITS / 2, SCREEN_UNITS / 2));
            }
            other => panic!("expected Move, got {other:?}"),
        }
    }

    #[test]
    fn mouse_drag_can_carry_cursor_back_to_local() {
        // v0.2.89: a held button no longer pins the cursor on the remote
        // screen. Cross-screen file drag needs the cursor to travel back with
        // the button held; the sustained-push ramp alone guards accidental
        // returns (the old gate stranded every drag at the edge).
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);

        let edge = srv.local_move_delta(960, 0, 0, -10);
        assert_eq!(edge, Some(ScreenEdge::Top));
        assert_eq!(srv.seat(), CursorSeat::Remote);

        srv.local_move_delta(960, 0, 0, -100);
        assert_eq!(srv.seat(), CursorSeat::Remote);

        srv.note_button(BTN_LEFT, true);
        assert_eq!(srv.buttons_down(), BTN_LEFT);

        // A single small push stays Remote (ramp still applies)...
        let edge = srv.local_move_delta(960, 0, 0, 101);
        assert_eq!(edge, None);
        assert_eq!(srv.seat(), CursorSeat::Remote);

        // ...a deliberate sustained push returns Local with the button held.
        let edge = srv.local_move_delta(960, 0, 0, 400);
        assert_eq!(edge, Some(ScreenEdge::Top));
        assert_eq!(srv.seat(), CursorSeat::Local);
    }

    #[test]
    fn input_client_flushes_held_keys_and_buttons_on_leave_and_peer_gone() {
        let mut cli = InputClient::new(MemorySink::default());
        let _ = cli.apply(InputEvent::enter(1)).unwrap();
        assert!(cli.focused());

        // Press Left Button and two keys (e.g. Shift 0xA0 and letter A 0x41)
        let _ = cli
            .apply(InputEvent {
                seq: 2,
                kind: InputKind::Button {
                    mask: BTN_LEFT,
                    down: true,
                },
            })
            .unwrap();
        let _ = cli.apply(InputEvent::key(3, 0xA0, true, 0)).unwrap();
        let _ = cli.apply(InputEvent::key(4, 0x41, true, 0)).unwrap();

        assert_eq!(cli.sink().buttons, BTN_LEFT);
        assert_eq!(cli.sink().keys_down.len(), 2);
        assert!(cli.sink().keys_down.contains(&0xA0));
        assert!(cli.sink().keys_down.contains(&0x41));

        // When Leave is applied, all held buttons and keys must be automatically released!
        let _ = cli.apply(InputEvent::leave(5)).unwrap();
        assert!(!cli.focused());
        assert_eq!(
            cli.sink().buttons,
            0,
            "mouse buttons must be flushed on leave"
        );
        assert!(
            cli.sink().keys_down.is_empty(),
            "held keys must be flushed on leave"
        );

        // Test on_peer_gone also flushes
        let _ = cli.apply(InputEvent::enter(6)).unwrap();
        let _ = cli.apply(InputEvent::key(7, 0x11, true, 0)).unwrap(); // Ctrl
        assert_eq!(cli.sink().keys_down.len(), 1);
        cli.on_peer_gone();
        assert!(!cli.focused());
        assert!(
            cli.sink().keys_down.is_empty(),
            "held keys must be flushed on peer gone"
        );
    }

    /// Map a wire Move coordinate to target pixels exactly like the
    /// platform sinks do (round to nearest over `dim - 1`).
    fn sink_px(u: i32, dim: i32) -> i32 {
        ((u as i64 * (dim - 1) as i64 + SCREEN_UNITS as i64 / 2) / SCREEN_UNITS as i64) as i32
    }

    /// Production 2026-11-14: a Windows hand driving the 1470x956 Mac
    /// stuttered horizontally. With 1000 wire units one unit spans 1.47 pt,
    /// so a steady 1 px/event hand landed as uneven 0/1/2 pt cursor steps.
    /// The wire resolution must carry every physical pixel of the peer.
    #[test]
    fn remote_motion_moves_narrow_peer_cursor_one_px_per_px() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Top);
        srv.set_remote_screen(Some((1470, 956)));
        assert_eq!(srv.local_move_delta(960, 0, 0, -4), Some(ScreenEdge::Top));
        // Get well inside the peer before measuring.
        assert_eq!(srv.local_move_delta(960, 540, 0, -200), None);
        srv.drain();
        let mut xs = Vec::new();
        for _ in 0..400 {
            assert_eq!(srv.local_move_delta(960, 540, 1, 0), None);
            for ev in srv.drain() {
                if let InputKind::Move { x, .. } = ev.kind {
                    xs.push(sink_px(x, 1470));
                }
            }
        }
        assert_eq!(xs.len(), 400, "every 1 px hand event must emit a move");
        let steps: Vec<i32> = xs.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(
            steps.iter().all(|&d| d == 1),
            "cursor must advance exactly 1 px per hand px, got steps {:?}",
            &steps[..steps.len().min(40)]
        );
    }

    #[test]
    fn move_frame_carries_full_wire_resolution() {
        let ev = InputEvent::move_to(7, SCREEN_UNITS - 3, 1234);
        let f = ev.to_frame().unwrap();
        assert_eq!(f.ty, TYPE_INPUT_MOVE_FINE);
        assert_eq!(InputEvent::from_frame(&f).unwrap(), ev);
    }

    /// Peers older than the fine wire only understand 0..=1000 moves: the
    /// downgrade must round to that grid, and a legacy frame must decode
    /// back onto the fine scale.
    #[test]
    fn legacy_move_frames_interoperate_with_fine_scale() {
        let ev = InputEvent::move_to(9, SCREEN_UNITS / 2 + 4, SCREEN_UNITS);
        let legacy = legacy_compat_frame(ev.to_frame().unwrap());
        assert_eq!(legacy.ty, TYPE_INPUT_MOVE);
        let rest = &legacy.payload[13..];
        assert_eq!(i32::from_be_bytes(rest[0..4].try_into().unwrap()), 500);
        assert_eq!(i32::from_be_bytes(rest[4..8].try_into().unwrap()), 1000);
        let back = InputEvent::from_frame(&legacy).unwrap();
        assert_eq!(back.seq, 9);
        assert_eq!(
            back.kind,
            InputKind::Move {
                x: SCREEN_UNITS / 2,
                y: SCREEN_UNITS
            }
        );
        // Non-move frames pass through untouched.
        let key = InputEvent {
            seq: 3,
            kind: InputKind::Key {
                code: 4,
                down: true,
                mods: 0,
            },
        }
        .to_frame()
        .unwrap();
        assert_eq!(legacy_compat_frame(key.clone()), key);
        assert_eq!(input_units_cap(), format!("inputunits={SCREEN_UNITS}"));
    }

    #[test]
    fn input_client_drop_releases_held_keys_and_side_buttons() {
        use std::sync::{Arc, Mutex};

        struct SharedSink(Arc<Mutex<MemorySink>>);
        impl InputSink for SharedSink {
            fn move_abs(&mut self, x: i32, y: i32) {
                self.0.lock().unwrap().move_abs(x, y);
            }
            fn button(&mut self, mask: u8, down: bool) {
                self.0.lock().unwrap().button(mask, down);
            }
            fn wheel(&mut self, dx: i16, dy: i16) {
                self.0.lock().unwrap().wheel(dx, dy);
            }
            fn key(&mut self, code: u16, down: bool, mods: u8) {
                self.0.lock().unwrap().key(code, down, mods);
            }
        }

        let shared = Arc::new(Mutex::new(MemorySink::default()));
        {
            let mut client = InputClient::new(SharedSink(Arc::clone(&shared)));
            client.apply(InputEvent::enter(1)).unwrap();
            client.apply(InputEvent::button(2, BTN_X1, true)).unwrap();
            client.apply(InputEvent::button(3, BTN_X2, true)).unwrap();
            client.apply(InputEvent::key(4, 0xA2, true, 0)).unwrap(); // VK_LCONTROL
            assert_eq!(shared.lock().unwrap().buttons, BTN_X1 | BTN_X2);
            assert_eq!(shared.lock().unwrap().keys_down, vec![0xA2]);
            // Drop without calling on_peer_gone (simulates task abort on reverse takeover).
        }
        let guard = shared.lock().unwrap();
        assert_eq!(guard.buttons, 0, "Drop must release held mouse buttons");
        assert!(
            guard.keys_down.is_empty(),
            "Drop must release held modifier keys"
        );
    }

    #[test]
    fn multi_hop_remote_edges_hop_across_hub_and_return_along_reverse_path() {
        // Topology: Local Mac (1470x956) --Top<->Bottom-- Hub (1920x1080) --Right<->Left-- Laptop (2560x1600)
        let mut srv = InputServer::new(1470, 956);
        srv.set_edge(ScreenEdge::Top);
        srv.set_entry_return_grace(std::time::Duration::from_secs(3));
        srv.set_remote_screen(Some((1920, 1080)));

        // 1. Cross Mac Top -> Hub Bottom (Bottom returns to Mac Top, Right hops to Laptop Left)
        assert_eq!(srv.local_move_delta(735, 0, 0, -10), Some(ScreenEdge::Top));
        srv.set_remote_topology_edges(
            Some(ScreenEdge::Bottom),
            ScreenEdge::Bottom.bit(),
            ScreenEdge::Right.bit(),
            [None, None, None, Some(ScreenEdge::Top)],
        );
        srv.drain();

        // Sweep across Hub to Right edge and push 14px past Right edge -> hop!
        // Works immediately without waiting 3s entry-return grace because Right != Bottom.
        assert_eq!(srv.local_move_delta(735, 478, 960, -400), None);
        assert_eq!(srv.take_remote_hop(), None);
        assert_eq!(
            srv.local_move_delta(735, 478, 14, 0),
            Some(ScreenEdge::Right)
        );
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let hop1 = srv.take_remote_hop().expect("must emit Right hop");
        assert_eq!(hop1.0, ScreenEdge::Right);
        assert_eq!(hop1.1, SCREEN_UNITS);
        let leave_old = srv.drain();
        assert_eq!(leave_old.len(), 1);
        assert_eq!(leave_old[0].kind, InputKind::Leave);

        // 2. Enter Laptop (Left entry returns to Hub via hop, no Local return edges on Laptop).
        srv.enter_remote_hop(
            ScreenEdge::Left,
            0,
            hop1.2,
            Some((2560, 1600)),
            0,
            ScreenEdge::Left.bit(),
            [None; 4],
        );
        let enter_laptop = srv.drain();
        assert_eq!(enter_laptop[0].kind, InputKind::Enter);
        assert!(matches!(enter_laptop[1].kind, InputKind::Move { x: 0, .. }));

        // Move into Laptop interior, then push firmly Left (>120px entry grace) -> hop BACK to Hub.
        assert_eq!(srv.local_move_delta(735, 478, 200, 0), None);
        assert_eq!(srv.local_move_delta(735, 478, -200, 0), None);
        assert_eq!(
            srv.local_move_delta(735, 478, -130, 0),
            Some(ScreenEdge::Left)
        );
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let hop2 = srv
            .take_remote_hop()
            .expect("Laptop Left push must hop back to Hub");
        assert_eq!(hop2.0, ScreenEdge::Left);

        // 3. Re-enter Hub at Right edge -> move down to Hub Bottom edge -> return to Local Mac!
        srv.enter_remote_hop(
            ScreenEdge::Right,
            SCREEN_UNITS,
            hop2.2,
            Some((1920, 1080)),
            ScreenEdge::Bottom.bit(),
            ScreenEdge::Right.bit(),
            [None, None, None, Some(ScreenEdge::Top)],
        );
        srv.drain();
        assert_eq!(srv.local_move_delta(735, 478, -300, 400), None);
        assert_eq!(
            srv.local_move_delta(735, 478, 0, 200),
            Some(ScreenEdge::Top)
        );
        assert_eq!(srv.take_remote_hop(), None);
        assert_eq!(srv.seat(), CursorSeat::Local);
    }

    #[test]
    fn take_left_button_for_drag_probe_spares_left_up_during_leave() {
        let mut cli = InputClient::new(MemorySink::default());
        cli.apply(InputEvent::enter(1)).unwrap();
        cli.apply(InputEvent::button(2, BTN_LEFT, true)).unwrap();
        cli.apply(InputEvent::button(3, BTN_RIGHT, true)).unwrap();
        cli.apply(InputEvent::key(4, 0xA0, true, 0)).unwrap();

        assert!(cli.take_left_button_for_drag_probe());
        assert!(!cli.take_left_button_for_drag_probe(), "one-shot transfer");
        cli.apply(InputEvent::leave(5)).unwrap();

        // Only RIGHT and Shift should have been released by Leave; LEFT stays down for drag-probe.
        let left_ups = cli
            .sink()
            .applied
            .iter()
            .filter(|k| {
                matches!(
                    k,
                    InputKind::Button {
                        mask,
                        down: false
                    } if *mask == BTN_LEFT
                )
            })
            .count();
        assert_eq!(left_ups, 0, "BTN_LEFT must stay down until probe completes");
        assert_eq!(cli.sink().buttons, BTN_LEFT);
        assert!(cli.sink().keys_down.is_empty());
    }

    #[test]
    fn refresh_remote_session_preserves_set_remote_position() {
        let mut srv = InputServer::new(1920, 1080);
        srv.force_remote_center();
        let initial = srv.drain();
        assert_eq!(initial.len(), 2);

        srv.set_remote_position(7500, 7500);
        srv.refresh_remote_session();
        let refreshed: Vec<InputKind> = srv.drain().into_iter().map(|ev| ev.kind).collect();
        assert_eq!(
            refreshed,
            vec![
                InputKind::Leave,
                InputKind::Enter,
                InputKind::Move { x: 7500, y: 7500 },
            ]
        );
    }

    #[test]
    fn unicode_input_roundtrips_validates_and_respects_keyboard_policy() {
        let ev = InputEvent::unicode(11, '中' as u32);
        let frame = ev.to_frame().unwrap();
        assert!(is_input_type(frame.ty));
        assert_eq!(frame.ty, TYPE_INPUT_UNICODE);
        assert_eq!(InputEvent::from_frame(&frame).unwrap(), ev);

        let nul = InputEvent::unicode(12, 0).to_frame().unwrap();
        assert!(InputEvent::from_frame(&nul).is_err());

        let mut bad_surrogate = ev.to_frame().unwrap();
        bad_surrogate.payload[13..17].copy_from_slice(&0xD800u32.to_be_bytes());
        assert!(InputEvent::from_frame(&bad_surrogate).is_err());

        let mut cli = InputClient::new(MemorySink::default());
        cli.apply(InputEvent::enter(1)).unwrap();
        cli.set_allow_keyboard(false);
        cli.apply(InputEvent::unicode(2, '文' as u32)).unwrap();
        assert!(cli.sink().unicode_chars.is_empty());
        assert_eq!(cli.dropped(), 1);

        cli.set_allow_keyboard(true);
        cli.apply(InputEvent::unicode(3, '字' as u32)).unwrap();
        assert_eq!(cli.sink().unicode_chars, vec!['字' as u32]);
    }

    #[test]
    fn enter_remote_center_roaming_allows_edge_return() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_entry_return_grace(std::time::Duration::ZERO);
        srv.enter_remote_center_roaming(
            ScreenEdge::Left,
            Some((1920, 1080)),
            ScreenEdge::Left.bit(),
            0,
            [Some(ScreenEdge::Right), None, None, None],
        );
        assert_eq!(srv.seat(), CursorSeat::Remote);
        assert_eq!(srv.remote_pos(), (SCREEN_UNITS / 2, SCREEN_UNITS / 2));
        let drained: Vec<InputKind> = srv.drain().into_iter().map(|e| e.kind).collect();
        assert_eq!(
            drained,
            vec![
                InputKind::Enter,
                InputKind::Move {
                    x: SCREEN_UNITS / 2,
                    y: SCREEN_UNITS / 2,
                },
            ]
        );
        // Move to left boundary (from center 5000 in 10000 scale = 960px), staying in Remote, then push past FAR_PUSH_RETURN_PX (12px).
        assert_eq!(srv.local_move_delta(960, 540, -960, 0), None);
        assert_eq!(srv.seat(), CursorSeat::Remote);
        let crossed = srv.local_move_delta(960, 540, -30, 0);
        assert_eq!(crossed, Some(ScreenEdge::Right));
        assert_eq!(srv.seat(), CursorSeat::Local);
    }

    #[test]
    fn touch_and_device_action_roundtrip_and_validate_bounds() {
        let touch = InputEvent::touch(21, 2, TOUCH_ACTION_MOVE, 4321, 8765, 32768);
        let frame = touch.to_frame().unwrap();
        assert!(is_input_type(frame.ty));
        assert_eq!(frame.ty, TYPE_INPUT_TOUCH);
        assert_eq!(frame.flags, 0);
        assert_eq!(InputEvent::from_frame(&frame).unwrap(), touch);

        let bad_action = InputEvent::touch(22, 0, 99, 100, 100, 0)
            .to_frame()
            .unwrap();
        assert_eq!(
            InputEvent::from_frame(&bad_action),
            Err(CoreError::InputFrame)
        );

        let bad_coord = InputEvent::touch(23, 0, TOUCH_ACTION_DOWN, SCREEN_UNITS + 1, 0, 0)
            .to_frame()
            .unwrap();
        assert_eq!(
            InputEvent::from_frame(&bad_coord),
            Err(CoreError::InputFrame)
        );

        let dev_act = InputEvent::device_action(24, DEVICE_ACTION_BACK);
        let da_frame = dev_act.to_frame().unwrap();
        assert!(is_input_type(da_frame.ty));
        assert_eq!(da_frame.ty, TYPE_INPUT_DEVICE_ACTION);
        assert_eq!(da_frame.flags, 0);
        assert_eq!(InputEvent::from_frame(&da_frame).unwrap(), dev_act);

        let bad_da = InputEvent::device_action(25, 0).to_frame().unwrap();
        assert_eq!(InputEvent::from_frame(&bad_da), Err(CoreError::InputFrame));

        let mut cli = InputClient::new(MemorySink::default());
        cli.apply(InputEvent::enter(1)).unwrap();
        cli.apply(touch).unwrap();
        cli.apply(dev_act).unwrap();
        assert_eq!(cli.sink().cursor, (4321, 8765));
        assert_eq!(cli.sink().applied.len(), 2);
    }

    #[test]
    fn resize_unchanged_dims_or_remote_screen_preserves_fractional_carry() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Right);
        // Sub-unit step on a 20000-wide peer: 1 px = 0.5 units.
        srv.set_remote_screen(Some((20_000, 1080)));
        assert_eq!(
            srv.local_move_delta(1920, 540, 1, 0),
            Some(ScreenEdge::Right)
        );
        let _ = srv.drain();
        let (rx0, _) = srv.remote_pos();

        // Accumulate 0.5 units (not enough to advance).
        assert_eq!(srv.local_move_delta(960, 540, 1, 0), None);
        assert_eq!(srv.remote_pos().0, rx0);

        // Repeated resize with identical dimensions must NOT wipe rem_frac_x.
        srv.resize(1920, 1080);
        // Even changing local dims with remote_screen=Some(...) must keep rem_frac_x.
        srv.resize(2560, 1440);
        assert_eq!(srv.local_move_delta(960, 540, 1, 0), None);
        assert_eq!(srv.remote_pos().0, rx0 + 1);

        // When remote_screen is None, actual local dimension change clears rem_frac.
        srv.set_remote_screen(None);
        assert_eq!(srv.local_move_delta(960, 540, 1, 0), None);
        // Same dims as set at line 3786 (`2560x1440`): must still preserve rem_frac_x.
        srv.resize(2560, 1440);
        assert_ne!(
            srv.rem_frac_x, 0,
            "unchanged dimensions must keep fractional carry"
        );
        // Actual dimension change when remote_screen=None clears rem_frac.
        srv.resize(1280, 720);
        assert_eq!(srv.rem_frac_x, 0);
    }

    #[test]
    fn exact_negative_multiples_yield_zero_drift() {
        let mut srv = InputServer::new(1000, 1000);
        srv.set_edge(ScreenEdge::Right);
        srv.set_remote_screen(Some((1000, 1000)));
        assert_eq!(
            srv.local_move_delta(1000, 500, 1, 0),
            Some(ScreenEdge::Right)
        );
        let _ = srv.drain();
        assert_eq!(srv.local_move_delta(500, 500, 50, 0), None);
        let (rx0, ry0) = srv.remote_pos();

        // Exact negative multiple: scaled = -1 * 10000 * 100 = -1_000_000, div = 100_000.
        // Remainder must be 0 (previously rem_euclid - div yielded -div, causing -1 drift).
        assert_eq!(srv.local_move_delta(500, 500, -1, -1), None);
        assert_eq!(srv.rem_frac_x, 0);
        assert_eq!(srv.rem_frac_y, 0);
        assert_eq!(srv.remote_pos(), (rx0 - 10, ry0 - 10));

        // Subsequent positive sub-multiple move must not suffer -1 carryover drift.
        srv.set_remote_screen(Some((2000, 2000)));
        assert_eq!(srv.local_move_delta(500, 500, -2, 0), None);
        assert_eq!(srv.rem_frac_x, 0);
        assert_eq!(srv.local_move_delta(500, 500, 1, 0), None);
        assert_eq!(srv.remote_pos().0, rx0 - 10 - 10 + 5);
    }

    #[test]
    fn buttons_down_clears_on_enter_and_sustained_push_return() {
        let mut srv = InputServer::new(1920, 1080);
        srv.set_edge(ScreenEdge::Right);
        srv.note_button(BTN_LEFT, true);
        assert_eq!(srv.buttons_down(), BTN_LEFT);
        assert_eq!(
            srv.local_move_delta(1920, 540, 2, 0),
            Some(ScreenEdge::Right)
        );
        assert_eq!(
            srv.buttons_down(),
            0,
            "enter_remote_on_edge must clear stale buttons_down"
        );

        // Move to interior, press button, then sustained-push return to local.
        assert_eq!(srv.local_move_delta(960, 540, 100, 0), None);
        srv.note_button(BTN_LEFT, true);
        assert_eq!(srv.buttons_down(), BTN_LEFT);
        assert_eq!(
            srv.local_move_delta(960, 540, -300, 0),
            Some(ScreenEdge::Right)
        );
        assert_eq!(srv.seat(), CursorSeat::Local);
        assert_eq!(
            srv.buttons_down(),
            0,
            "sustained-push return must clear buttons_down"
        );
    }

    #[test]
    fn right_and_left_inward_delta_does_not_cross() {
        let mut right = InputServer::new(1920, 1080);
        right.set_edge(ScreenEdge::Right);
        assert_eq!(right.local_move_delta(1920, 540, -1, 0), None);
        assert_eq!(right.seat(), CursorSeat::Local);
        assert_eq!(
            right.local_move_delta(1920, 540, 0, 0),
            Some(ScreenEdge::Right)
        );

        let mut left = InputServer::new(1920, 1080);
        left.set_edge(ScreenEdge::Left);
        assert_eq!(left.local_move_delta(0, 540, 1, 0), None);
        assert_eq!(left.local_move_delta(3, 540, 2, 0), None);
        assert_eq!(left.seat(), CursorSeat::Local);
        assert_eq!(left.local_move_delta(3, 540, -1, 0), Some(ScreenEdge::Left));
    }
}
