// SPDX-License-Identifier: Apache-2.0 OR MIT
//! OS clipboard, conservative insert, and allowlist-driven app open.
//! insert() and open() only run on a user click.

pub(super) use std::sync::{Arc, Mutex};
pub(super) use tetherly_core::{
    insertion_plan, Clip, CoreError, InsertionPlan, Insertor, NotificationPayload,
    NotificationUrgency, Notifier, Opener,
};

pub mod cursor_shield;
pub mod drag_probe;
pub mod drag_source;
pub mod input_queue;
pub use input_queue::{input_hook_channel, InputHookReceiver, InputHookSender};
pub mod tray;

mod clipboard;
pub use clipboard::*;
mod opener_session;
#[cfg(windows)]
pub(crate) use opener_session::open_as_console_user;
#[cfg(windows)]
pub(crate) use opener_session::run_command_as_console_user;
#[cfg(windows)]
pub(crate) use opener_session::spawn_as_console_user;
#[cfg(windows)]
#[allow(unused_imports)]
pub(crate) use opener_session::ConsoleUserChild;
pub use opener_session::*;
mod notifier_insert;
pub use notifier_insert::*;
mod input_sink;
pub use input_sink::*;
mod cursor_warp;
#[cfg(any(target_os = "macos", test))]
pub(crate) use cursor_warp::mac_roaming_recenter_needed;
pub(crate) use cursor_warp::roaming_recenter_target;
#[cfg_attr(not(windows), allow(dead_code, unused_imports))]
pub(crate) use cursor_warp::system_cursor;
#[cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]
pub(crate) use cursor_warp::warp_marker_fresh;
#[cfg(any(target_os = "macos", test))]
#[allow(unused_imports)]
pub(crate) use cursor_warp::CursorHideOwner;
#[cfg(any(target_os = "macos", test))]
#[allow(unused_imports)]
pub(crate) use cursor_warp::CursorOp;
#[cfg(any(target_os = "macos", test))]
#[allow(unused_imports)]
pub(crate) use cursor_warp::DeskflowCursorOwners;
pub use cursor_warp::*;
mod keymap_display;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use keymap_display::hook_delta_is_bogus;
#[cfg_attr(not(windows), allow(dead_code, unused_imports))]
pub(crate) use keymap_display::mouse_data_high_word_signed;
#[cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]
pub(crate) use keymap_display::tap_reports_button;
#[cfg_attr(not(windows), allow(dead_code, unused_imports))]
pub(crate) use keymap_display::wheel_accumulate;
#[cfg_attr(not(windows), allow(dead_code, unused_imports))]
pub(crate) use keymap_display::xbutton_mask;
#[cfg_attr(not(windows), allow(dead_code))]
#[allow(unused_imports)]
pub(crate) use keymap_display::WHEEL_DELTA;
pub use keymap_display::*;
#[allow(unused_imports)]
pub(crate) use keymap_display::{bump_cursor_baseline_epoch, cursor_baseline_epoch};
pub use keymap_display::{cached_virtual_desktop_bounds, virtual_desktop_bounds};
mod hooks_win;
pub use hooks_win::*;
mod hooks_mac;
pub use hooks_mac::*;
pub mod hotkeys;
pub use hotkeys::*;
pub mod fullscreen;
pub use fullscreen::*;
mod responsiveness;
pub use responsiveness::*;
mod sys_probe;
pub use sys_probe::*;
#[cfg(test)]
mod tests;
