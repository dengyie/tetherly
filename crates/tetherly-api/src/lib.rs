// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Versioned control-client contract (ADR-139).
//!
//! Every type a client sees on `/api/v1` lives here and nowhere else. The
//! daemon converts its internal reports into these DTOs; the desktop/web
//! client consumes TypeScript generated from them (see the `bindings` test,
//! which fails when `client/src/lib/api/gen/api.ts` drifts). This crate must
//! not depend on `tetherly-node` internals.

mod codegen;
mod common;
mod continuity;
mod devices;
mod events;
mod files;
mod input_layout;
mod peripherals;
mod screen;
mod system;

pub use common::*;
pub use continuity::*;
pub use devices::*;
pub use events::*;
pub use files::*;
pub use input_layout::*;
pub use peripherals::*;
pub use screen::*;
pub use system::*;

/// `GET /api/v1/remote/session/audio` — bidirectional screen audio status & counters.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RemoteSessionAudioStatus {
    pub enabled: bool,
    pub muted: bool,
    pub available: bool,
    pub backend: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub frames_tx: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub frames_rx: u64,
}

/// `PATCH /api/v1/remote/session/audio` — toggle enabled or muted state.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct RemoteSessionAudioPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub muted: Option<bool>,
}
