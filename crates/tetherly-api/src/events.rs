// SPDX-License-Identifier: Apache-2.0 OR MIT
use crate::*;
use serde::{ser::SerializeStruct, Deserialize, Serialize};

/// One internal diagnostic event forwarded verbatim onto
/// `/api/v1/events` ([`Event::Diagnostic`], §216). `kind` is the internal
/// event's snake_case tag (e.g. `audit_event_recorded`,
/// `camera_session_started`); `payload` carries that event's fields exactly
/// as the retired `/api/events` stream emitted them, so CLI watchers keep
/// their field-level parsing contract while moving to the v1 transport.
/// Bodies, OTP digits, and clipboard text never appear in payloads (the
/// internal event enum enforces this upstream).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DiagnosticFrame {
    pub kind: String,
    // Arbitrary JSON by design; the internal event enum is the schema. Kept
    // `unknown` in TS so consumers narrow it themselves.
    #[cfg_attr(test, ts(type = "unknown"))]
    pub payload: serde_json::Value,
}

/// Event-stream topics (`?topics=a,b`). Also the resource an
/// [`Event::Invalidated`] tells the client to refetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Devices,
    Pairing,
    Input,
    System,
    Layout,
    Transfers,
    Inbox,
    Activity,
    Clipboard,
    Settings,
    /// v0.2.89 shared shelf (local and peers' catalogs).
    Shelf,
}

impl Topic {
    pub const ALL: [Topic; 11] = [
        Topic::Devices,
        Topic::Pairing,
        Topic::Input,
        Topic::System,
        Topic::Layout,
        Topic::Transfers,
        Topic::Inbox,
        Topic::Activity,
        Topic::Clipboard,
        Topic::Settings,
        Topic::Shelf,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Topic::Devices => "devices",
            Topic::Pairing => "pairing",
            Topic::Input => "input",
            Topic::System => "system",
            Topic::Layout => "layout",
            Topic::Transfers => "transfers",
            Topic::Inbox => "inbox",
            Topic::Activity => "activity",
            Topic::Clipboard => "clipboard",
            Topic::Settings => "settings",
            Topic::Shelf => "shelf",
        }
    }

    pub fn parse(s: &str) -> Option<Topic> {
        Topic::ALL.into_iter().find(|t| t.as_str() == s)
    }

    /// Parse a comma-separated list; `Err` carries the first unknown name.
    pub fn parse_list(s: &str) -> Result<Vec<Topic>, String> {
        s.split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| Topic::parse(t).ok_or_else(|| t.to_string()))
            .collect()
    }
}

/// One event on `/api/v1/events`. State-bearing events carry the resource's
/// full current value (clients replace, never merge); `invalidated` asks the
/// client to refetch a resource that has no pushed form yet; `diagnostic`
/// forwards a single internal telemetry event verbatim (§216).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "type")]
pub enum Event {
    #[serde(rename = "snapshot")]
    Snapshot { snapshot: Snapshot },
    #[serde(rename = "diagnostic")]
    Diagnostic {
        // Flattened so the wire `data` payload is the bare
        // `{kind, payload}` frame — one unwrap for CLI consumers (§216).
        #[serde(flatten)]
        diagnostic: DiagnosticFrame,
    },
    #[serde(rename = "device.updated")]
    DeviceUpdated { device: Device },
    #[serde(rename = "device.removed")]
    DeviceRemoved { id: String },
    #[serde(rename = "pairing.changed")]
    PairingChanged { pairing: Pairing },
    #[serde(rename = "input.changed")]
    InputChanged { input: Input },
    #[serde(rename = "system.changed")]
    SystemChanged { system: System },
    #[serde(rename = "transfers.changed")]
    TransfersChanged { transfers: Transfers },
    #[serde(rename = "inbox.changed")]
    InboxChanged { inbox: Inbox },
    #[serde(rename = "layout.changed")]
    LayoutChanged { layout: Layout },
    #[serde(rename = "settings.changed")]
    SettingsChanged { settings: Settings },
    #[serde(rename = "activity.changed")]
    ActivityChanged { activity: Activity },
    #[serde(rename = "invalidated")]
    Invalidated { topic: Topic },
}

impl Event {
    /// Wire name: the `type` tag and the SSE `event:` field.
    pub fn name(&self) -> &'static str {
        match self {
            Event::Snapshot { .. } => "snapshot",
            Event::Diagnostic { .. } => "diagnostic",
            Event::DeviceUpdated { .. } => "device.updated",
            Event::DeviceRemoved { .. } => "device.removed",
            Event::PairingChanged { .. } => "pairing.changed",
            Event::InputChanged { .. } => "input.changed",
            Event::SystemChanged { .. } => "system.changed",
            Event::TransfersChanged { .. } => "transfers.changed",
            Event::InboxChanged { .. } => "inbox.changed",
            Event::LayoutChanged { .. } => "layout.changed",
            Event::SettingsChanged { .. } => "settings.changed",
            Event::ActivityChanged { .. } => "activity.changed",
            Event::Invalidated { .. } => "invalidated",
        }
    }

    /// Topic used for `?topics=` filtering; `None` (snapshot) always passes.
    /// `diagnostic` also always passes: CLI watchers subscribe without topics
    /// and every diagnostic family must reach them (matches the legacy
    /// `/api/events` behavior it replaces, §216).
    pub fn topic(&self) -> Option<Topic> {
        match self {
            Event::Snapshot { .. } | Event::Diagnostic { .. } => None,
            Event::DeviceUpdated { .. } | Event::DeviceRemoved { .. } => Some(Topic::Devices),
            Event::PairingChanged { .. } => Some(Topic::Pairing),
            Event::InputChanged { .. } => Some(Topic::Input),
            Event::SystemChanged { .. } => Some(Topic::System),
            Event::TransfersChanged { .. } => Some(Topic::Transfers),
            Event::InboxChanged { .. } => Some(Topic::Inbox),
            Event::LayoutChanged { .. } => Some(Topic::Layout),
            Event::SettingsChanged { .. } => Some(Topic::Settings),
            Event::ActivityChanged { .. } => Some(Topic::Activity),
            Event::Invalidated { topic } => Some(*topic),
        }
    }
}

/// SSE `data:` payload: `{"seq":…,"type":…,"data":<bare payload>}`. `seq` is
/// also the SSE `id:` and strictly increases within one daemon run; a run
/// starts above any earlier run's range, so a stale `Last-Event-ID` resyncs
/// via snapshot. `data` is uniform across every event name so consumers do a
/// single dumb unwrap instead of per-variant field lookup.
impl EventEnvelope {
    fn tagged(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::to_value(&self.event)
    }
}

impl Serialize for EventEnvelope {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let event = self.tagged().map_err(serde::ser::Error::custom)?;
        // The tagged event is `{type, <payload fields>}`; strip `type` and the
        // rest becomes the uniform bare `data` payload.
        let mut obj = event;
        let ty = match obj {
            serde_json::Value::Object(ref mut map) => map.remove("type"),
            _ => None,
        }
        .unwrap_or(serde_json::Value::Null);
        let mut st = s.serialize_struct("EventEnvelope", 3)?;
        st.serialize_field("seq", &self.seq)?;
        st.serialize_field("type", &ty)?;
        st.serialize_field("data", &obj)?;
        st.end()
    }
}

impl<'de> Deserialize<'de> for EventEnvelope {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Raw {
            seq: u64,
            #[serde(rename = "type")]
            ty: String,
            data: serde_json::Value,
        }
        let raw = Raw::deserialize(d)?;
        let mut obj = match raw.data {
            serde_json::Value::Null => serde_json::Value::Object(Default::default()),
            v @ serde_json::Value::Object(_) => v,
            other => serde_json::json!({ "value": other }),
        };
        let Some(map) = obj.as_object_mut() else {
            return Err(serde::de::Error::custom("data must be an object"));
        };
        map.insert("type".into(), raw.ty.into());
        let event = serde_json::from_value(obj).map_err(serde::de::Error::custom)?;
        Ok(Self {
            seq: raw.seq,
            event,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct EventEnvelope {
    #[cfg_attr(test, ts(type = "number"))]
    pub seq: u64,
    // Serialized by hand (see the impl above): the wire carries the bare
    // payload, not the nested event enum.
    #[cfg_attr(test, ts(type = "unknown"))]
    pub event: Event,
}
