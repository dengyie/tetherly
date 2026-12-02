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
