// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Shared CLI clap subcommand trees, dispatch handlers, and loopback helpers
//! reused by both the `tetherly` daemon binary and `tetherly-cli`.

pub(crate) use crate as tetherly_node;
#[cfg(test)]
pub use crate::{Node, NodeConfig};

pub use anyhow::{Context, Result};
pub use clap::{Parser, Subcommand};
pub use std::net::SocketAddr;
pub use std::path::PathBuf;
pub use std::sync::{Arc, Mutex};
pub use tracing::{info, warn};

pub mod cli_device;
pub mod cli_ops;
pub mod cli_screen;
pub mod cli_tools;

pub use cli_device::*;
pub use cli_ops::*;
pub use cli_screen::*;
pub use cli_tools::*;

pub mod cmd_action;
pub mod cmd_ancs;
pub mod cmd_audio;
pub mod cmd_audit;
pub mod cmd_bench;
pub mod cmd_camera;
pub mod cmd_clip;
pub mod cmd_core_shared;
pub mod cmd_display;
pub mod cmd_files;
pub mod cmd_focus;
pub mod cmd_handoff;
pub mod cmd_input;
pub mod cmd_locate;
pub mod cmd_media;
pub mod cmd_messages;
pub mod cmd_mic;
pub mod cmd_notify;
pub mod cmd_peers;
pub mod cmd_power;
pub mod cmd_profile;
pub mod cmd_screen;
pub mod cmd_screen_encoding;
pub mod cmd_screen_overlay;
pub mod cmd_screen_quality;
pub mod cmd_screen_replay;
pub mod cmd_screen_session;
pub mod cmd_screen_tile;
pub mod cmd_service;
pub mod cmd_topology;
pub mod util;

pub use cmd_core_shared as cmd_core;
pub use cmd_service::ServiceAction;

#[cfg(test)]
mod v1_cli_report_tests {
    /// Ensure every v1 Screen/Input response type used by CLI handlers
    /// deserializes cleanly without the legacy `"ok": true` wrapper field.
    #[test]
    fn cli_v1_reports_deserialize_without_ok_field() {
        let input_ctrl = tetherly_api::InputControl {
            action: "started".into(),
            seat: "local".into(),
            channel_open: false,
            peer: None,
            timestamp_ms: 1,
        };
        let bytes = serde_json::to_vec(&input_ctrl).unwrap();
        let parsed: tetherly_api::InputControl = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed, input_ctrl);

        let screen_ctrl = tetherly_api::ScreenControl {
            action: "started".into(),
            state: "streaming".into(),
            allowed: true,
            peer: Some("tdev_a".into()),
            timestamp_ms: 1,
        };
        let bytes = serde_json::to_vec(&screen_ctrl).unwrap();
        let parsed: tetherly_api::ScreenControl = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed, screen_ctrl);

        let bitrate = tetherly_api::ScreenBitrate {
            bitrate_bps: 4_000_000,
            bitrate_kbps: 4000,
            min_bps: 500_000,
            max_bps: 20_000_000,
            timestamp_ms: 1,
        };
        let bytes = serde_json::to_vec(&bitrate).unwrap();
        let parsed: tetherly_api::ScreenBitrate = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.bitrate_kbps, 4000);
    }
}
